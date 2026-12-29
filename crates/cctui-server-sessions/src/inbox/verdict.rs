//! The daemon's `CommandResult` settles a reply, not the dispatch `Ok`.
//!
//! The batch is stamped with its command id before the send, since the verdict
//! can beat the settle and reach any replica. A batch with no verdict is never
//! resent: the daemon has no turn dedupe, so a resend could land twice.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use super::claim::Held;
use crate::bus::BusError;
use crate::context::SessionsContext;
use crate::outbox::Retry;

pub const UNCONFIRMED_AFTER: Duration = Duration::from_mins(10);

pub const UNCONFIRMED: &str =
    "the daemon never confirmed this delivery; it was not resent automatically";

pub const REFUSED: &str = "the daemon refused the reply";

pub(crate) const RECEIPT_MARKER: &str = "[cctui-inbox-receipt ";

pub struct Reply {
    pub text: String,
    pub ask_picks: Option<Vec<Vec<usize>>>,
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn dispatch<S: SessionsContext>(
    state: &S,
    session_id: &str,
    held: Held,
    reply: Reply,
) -> (Uuid, Result<(), crate::bus::BusError>) {
    let Held { batch_id, .. } = held;
    let command_id = Uuid::new_v4();
    // The v8 id distinguishes text with an echo marker from legacy replies
    // and structured answers, which cannot carry a text receipt.
    let (command_id, text) = if reply.ask_picks.is_none() {
        let id = uuid::Builder::from_custom_bytes(*command_id.as_bytes()).into_uuid();
        (id, format!("{} {RECEIPT_MARKER}{id}]", reply.text))
    } else {
        (command_id, reply.text)
    };
    let env = state.resume_env_for_session(session_id).await;
    match stamp(state.pool(), held, session_id, command_id).await {
        Ok(true) => {}
        Ok(false) => return (command_id, Err(BusError::Closed)),
        Err(e) => {
            tracing::warn!(%batch_id, %command_id, "inbox: stamping the command failed: {e}");
            return (command_id, Err(BusError::Closed));
        }
    }
    let dispatch = crate::ws::send_tracked(
        state,
        session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Reply {
            local_id: session_id.to_owned(),
            recover_auth: false,
            text,
            ask_picks: reply.ask_picks,
            env,
            command_id: Some(command_id),
            turn_id: Some(batch_id),
        },
    )
    .await;
    let dispatch = match dispatch {
        Err(error) if error.may_have_delivered() => {
            tracing::warn!(%command_id, %error, "inbox: reply may already have reached its daemon");
            Ok(())
        }
        Err(error) => {
            if let Err(e) = clear_stamp(state.pool(), held, command_id).await {
                tracing::warn!(%command_id, "inbox: clearing an unsent command failed: {e}");
                // The lease recovery will retain the stamped command.
                return (command_id, Ok(()));
            }
            Err(error)
        }
        Ok(()) => Ok(()),
    };
    (command_id, dispatch)
}

async fn stamp(
    pool: &PgPool,
    held: Held,
    session_id: &str,
    command_id: Uuid,
) -> sqlx::Result<bool> {
    sqlx::query(
        "UPDATE inbox_events SET command_id = $3, delivered_session_id = $4, delivery_verdict = NULL \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2 \
           AND command_id IS NULL AND next_attempt_at >= now()",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .bind(command_id)
    .bind(session_id)
    .execute(pool)
    .await
    .map(|done| done.rows_affected() > 0)
}

async fn clear_stamp(pool: &PgPool, held: Held, command_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE inbox_events SET command_id = NULL, delivered_session_id = NULL, delivery_verdict = NULL \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2 AND command_id = $3",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .bind(command_id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Settles a batch whose reply was queued for the daemon. `Some` when the
/// daemon already refused it: the batch went back to retry.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn settle_sent(
    pool: &PgPool,
    held: Held,
    session_id: &str,
    command_id: Uuid,
) -> sqlx::Result<Option<Retry>> {
    let batch_id = held.batch_id;
    let mut tx = pool.begin().await?;
    let verdicts: Vec<(Option<Uuid>, Option<String>)> = sqlx::query_as(
        "SELECT command_id, delivery_verdict FROM inbox_events \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2 FOR UPDATE",
    )
    .bind(batch_id)
    .bind(held.token)
    .fetch_all(&mut *tx)
    .await?;
    let refused =
        verdicts.iter().any(|(cmd, v)| *cmd == Some(command_id) && v.as_deref() == Some("refused"));
    if refused {
        let retry = super::claim::record_ambiguous_failure(&mut *tx, held, REFUSED).await?;
        crate::turn_dedupe::release_refused(&mut *tx, session_id, batch_id, command_id).await?;
        tx.commit().await?;
        return Ok(retry);
    }
    sqlx::query(
        "UPDATE inbox_events \
         SET status = 'delivered', delivered_at = now(), delivered_session_id = $2, \
             delivered_as = 'reply', last_error = NULL, \
             delivery_verdict = CASE WHEN command_id = $3 AND delivery_verdict = 'confirmed' \
                                     THEN 'confirmed' ELSE 'awaiting' END, \
             command_id = $3 \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $4",
    )
    .bind(batch_id)
    .bind(session_id)
    .bind(command_id)
    .bind(held.token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(None)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Applied {
    /// No inbox or scheduled row carries this command.
    Unknown,
    Confirmed,
    /// Recorded on a batch its worker has not settled yet.
    RefusedInFlight,
    Retried(Retry),
}

/// Applies a daemon's `CommandResult` to the batch stamped with `command_id`.
/// Only the machine the batch's session runs on can settle it.
pub async fn apply(
    pool: &PgPool,
    machine_id: Uuid,
    command_id: Uuid,
    ok: bool,
    error: Option<&str>,
) -> sqlx::Result<Applied> {
    if ok {
        if command_id.get_version_num() == 8 {
            // Some daemons report success even when the harness rejected the submit.
            return Ok(Applied::Unknown);
        }
        let done = sqlx::query(
            "UPDATE inbox_events e \
             SET delivery_verdict = 'confirmed', \
                 last_error = CASE WHEN e.status = 'delivered' THEN NULL ELSE e.last_error END \
             FROM inbox_lanes l, sessions s \
             WHERE l.id = e.lane_id AND s.id = COALESCE(e.delivered_session_id, l.session_id) \
               AND e.command_id = $1 AND s.machine_uuid = $2 \
               AND e.status IN ('claimed', 'delivered')",
        )
        .bind(command_id)
        .bind(machine_id)
        .execute(pool)
        .await?;
        return Ok(if done.rows_affected() == 0 { Applied::Unknown } else { Applied::Confirmed });
    }
    if !crate::keepalive::refused_before_harness(error) {
        // A harness can submit the reply and then lose its response. Keep
        // the correlation so it can settle later, without sending it twice.
        return Ok(Applied::Unknown);
    }
    refuse(pool, machine_id, command_id, error.unwrap_or(REFUSED)).await
}

async fn refuse(
    pool: &PgPool,
    machine_id: Uuid,
    command_id: Uuid,
    error: &str,
) -> sqlx::Result<Applied> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT e.batch_id, e.status, s.id \
         FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
         JOIN sessions s ON s.id = COALESCE(e.delivered_session_id, l.session_id) \
         WHERE e.command_id = $1 AND s.machine_uuid = $2 AND e.batch_id IS NOT NULL \
           AND e.status IN ('claimed', 'delivered') \
           AND e.delivery_verdict IS DISTINCT FROM 'confirmed' \
         FOR UPDATE OF e",
    )
    .bind(command_id)
    .bind(machine_id)
    .fetch_all(&mut *tx)
    .await?;
    let Some((batch_id, _, session_id)) = rows.first().cloned() else {
        return Ok(Applied::Unknown);
    };
    if rows.iter().any(|(_, status, _)| status == "claimed") {
        sqlx::query(
            "UPDATE inbox_events SET delivery_verdict = 'refused' \
             WHERE command_id = $1 AND status = 'claimed'",
        )
        .bind(command_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(Applied::RefusedInFlight);
    }
    let held = Held { batch_id, token: Uuid::new_v4() };
    sqlx::query(
        "UPDATE inbox_events \
         SET status = 'claimed', delivered_at = NULL, delivered_session_id = NULL, \
             delivered_as = NULL, command_id = NULL, delivery_verdict = NULL, claim_token = $2 \
         WHERE command_id = $1 AND status = 'delivered'",
    )
    .bind(command_id)
    .bind(held.token)
    .execute(&mut *tx)
    .await?;
    let Some(retry) = super::claim::record_ambiguous_failure(&mut *tx, held, error).await? else {
        return Ok(Applied::Unknown);
    };
    crate::turn_dedupe::release_refused(&mut *tx, &session_id, batch_id, command_id).await?;
    tx.commit().await?;
    Ok(Applied::Retried(retry))
}

/// The batch stamped with `command_id`; a refusal takes the stamp off.
async fn batch_of(pool: &PgPool, command_id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT batch_id FROM inbox_events \
         WHERE command_id = $1 AND batch_id IS NOT NULL LIMIT 1",
    )
    .bind(command_id)
    .fetch_optional(pool)
    .await
}

async fn tell_owner<S: SessionsContext>(state: &S, batch_id: Uuid, reason: &str) {
    match super::guards::dead_after_refusal(state.pool(), batch_id, reason).await {
        Ok(Some(notice)) => super::guards::alert(state, notice),
        Ok(None) => {}
        Err(e) => tracing::error!(%batch_id, "inbox: a dead batch was not reported: {e}"),
    }
}

pub async fn on_command_result<S: SessionsContext>(
    state: &S,
    machine_id: Uuid,
    command_id: Uuid,
    ok: bool,
    error: Option<&str>,
) {
    let pool = state.pool();
    let refused = if ok { None } else { batch_of(pool, command_id).await.ok().flatten() };
    match apply(pool, machine_id, command_id, ok, error).await {
        Ok(Applied::Retried(Retry::Dead { attempts })) => {
            tracing::error!(%command_id, attempts, "inbox batch dead-lettered after a refusal");
            if let Some(batch_id) = refused {
                tell_owner(state, batch_id, error.unwrap_or(REFUSED)).await;
            }
        }
        Ok(Applied::Retried(Retry::After { secs, .. })) => {
            tracing::warn!(%command_id, retry_in_secs = secs, "inbox reply refused, retrying");
        }
        Ok(_) => {}
        Err(e) => tracing::error!(%command_id, "inbox: applying a delivery verdict failed: {e}"),
    }
}

/// Look for the exact receipt text written by the adapter. A turn id alone
/// can refer to a delayed echo from the preceding submission.
#[tracing::instrument(target = "otel", skip_all)]
async fn settle_receipts(pool: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "WITH received AS ( \
           SELECT e.id, e.command_id FROM inbox_events e \
           WHERE e.status IN ('claimed', 'delivered') AND e.delivered_session_id IS NOT NULL \
             AND (e.delivery_verdict IS NULL OR e.delivery_verdict IN ('awaiting', 'unconfirmed')) \
             AND substring(e.command_id::text from 15 for 1) = '8' \
             AND EXISTS (SELECT 1 FROM stream_events m WHERE m.session_id = e.delivered_session_id \
               AND m.turn_id = e.batch_id AND m.event_type = 'message' \
               AND ((m.payload->>'role' = 'user' AND strpos(m.payload->>'text', $1 || e.command_id::text || ']') > 0) OR \
                    (m.payload->>'type' = 'userMessage' AND EXISTS ( \
                      SELECT 1 FROM jsonb_array_elements(CASE WHEN jsonb_typeof(m.payload->'content') = 'array' \
                           THEN m.payload->'content' ELSE '[]'::jsonb END) part \
                      WHERE part->>'type' = 'text' AND strpos(part->>'text', $1 || e.command_id::text || ']') > 0)))) \
           LIMIT 200 \
         ) UPDATE inbox_events e SET delivery_verdict = 'confirmed', last_error = NULL \
         FROM received WHERE e.id = received.id AND e.command_id = received.command_id \
           AND (e.delivery_verdict IS NULL OR e.delivery_verdict IN ('awaiting', 'unconfirmed'))",
    )
    .bind(RECEIPT_MARKER)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Batches still awaiting a verdict past [`UNCONFIRMED_AFTER`].
#[tracing::instrument(target = "otel", skip_all)]
pub async fn mark_unconfirmed(pool: &PgPool) -> sqlx::Result<u64> {
    settle_receipts(pool).await?;
    sqlx::query(
        "UPDATE inbox_events SET delivery_verdict = 'unconfirmed', last_error = $2 \
         WHERE delivery_verdict = 'awaiting' AND status = 'delivered' \
           AND delivered_at < now() - $1::interval",
    )
    .bind(UNCONFIRMED_AFTER)
    .bind(UNCONFIRMED)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}
