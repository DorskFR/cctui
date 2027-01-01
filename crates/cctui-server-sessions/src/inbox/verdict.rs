//! The daemon's `CommandResult` settles a reply, not the dispatch `Ok`.
//!
//! The batch is stamped with its command id before the send, since the verdict
//! can beat the settle and reach any replica. A batch with no verdict
//! goes out again only when its connection turns out to have been dead
//! ([`crate::unanswered`]). One whose send failed is retried here, and the daemon
//! may have it all the same: it goes out under the same command, which the daemon
//! gives to the agent once.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use super::claim::Held;
use crate::context::SessionsContext;
use crate::outbox::Retry;

pub const UNCONFIRMED_AFTER: Duration = Duration::from_mins(10);

pub const UNCONFIRMED: &str =
    "the daemon never confirmed this delivery; it may still arrive when its machine reconnects";

pub const REFUSED: &str = "the daemon refused the reply";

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
    let fresh = Uuid::new_v4();
    let command_id = match stamp(state.pool(), held, fresh).await {
        Ok(stamped) => stamped.unwrap_or(fresh),
        Err(e) => {
            tracing::warn!(%batch_id, "inbox: stamping the command failed: {e}");
            fresh
        }
    };
    crate::lending::others_speak(state.bus(), session_id, Some(command_id));
    let env = state.resume_env_for_session(session_id).await;
    let dispatch = crate::ws::send_tracked(
        state,
        session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Reply {
            local_id: session_id.to_owned(),
            recover_auth: false,
            text: reply.text,
            ask_picks: reply.ask_picks,
            env,
            command_id: Some(command_id),
            turn_id: Some(batch_id),
            prompt_id: None,
        },
    )
    .await;
    (command_id, dispatch)
}

/// The command the batch goes out under: that of an earlier try, unless the daemon refused it. It
/// refuses one it was cut short with for two hours.
#[tracing::instrument(target = "otel", skip_all)]
async fn stamp(pool: &PgPool, held: Held, fresh: Uuid) -> sqlx::Result<Option<Uuid>> {
    let stamped: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE inbox_events \
         SET command_id = CASE WHEN delivery_verdict = 'refused' THEN $3 \
                               ELSE COALESCE(command_id, $3) END, \
             delivery_verdict = NULL \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2 \
         RETURNING command_id",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .bind(fresh)
    .fetch_all(pool)
    .await?;
    Ok(stamped.first().copied())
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
        tx.commit().await?;
        release_turn(pool, session_id, batch_id, command_id).await;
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

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn release_turn(pool: &PgPool, session_id: &str, batch_id: Uuid, command_id: Uuid) {
    if let Err(e) =
        crate::turn_dedupe::release_refused(pool, session_id, batch_id, command_id).await
    {
        tracing::warn!(%batch_id, %command_id, "inbox: releasing a refused turn failed: {e}");
    }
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
        let done = sqlx::query(
            "UPDATE inbox_events e \
             SET delivery_verdict = 'confirmed', \
                 last_error = CASE WHEN e.status = 'delivered' THEN NULL ELSE e.last_error END \
             FROM inbox_lanes l JOIN sessions s ON s.id = l.session_id \
             WHERE l.id = e.lane_id AND e.command_id = $1 AND s.machine_uuid = $2 \
               AND e.status IN ('claimed', 'delivered')",
        )
        .bind(command_id)
        .bind(machine_id)
        .execute(pool)
        .await?;
        return Ok(if done.rows_affected() == 0 { Applied::Unknown } else { Applied::Confirmed });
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
        "SELECT e.batch_id, e.status, l.session_id \
         FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
         JOIN sessions s ON s.id = l.session_id \
         WHERE e.command_id = $1 AND s.machine_uuid = $2 AND e.batch_id IS NOT NULL \
           AND e.status IN ('claimed', 'delivered') \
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
    tx.commit().await?;
    release_turn(pool, &session_id, batch_id, command_id).await;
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

/// Batches still awaiting a verdict past [`UNCONFIRMED_AFTER`].
#[tracing::instrument(target = "otel", skip_all)]
pub async fn mark_unconfirmed(pool: &PgPool) -> sqlx::Result<u64> {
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
