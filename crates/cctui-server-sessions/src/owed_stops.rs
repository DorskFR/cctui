//! Stops of archived sessions that have not reached their machine.
//!
//! A person's archive notes what it has to stop, and the note goes once the
//! command is on its way. [`sweep`] sends what is left as soon as the machine
//! is back. A note counts only for the archive it was written for, and waking
//! a session withdraws its note first, so a late stop never meets a session
//! that goes on.

use std::collections::HashSet;
use std::time::Duration;

use cctui_proto::adapter::{AdapterCommand, RemoveInitiator};
use sqlx::PgPool;
use uuid::Uuid;

use crate::context::SessionsContext;

/// Past the undo window and the teardown that follows it.
const DUE_AFTER: Duration = Duration::from_secs(30);

/// A machine away for longer is not coming back to the same agents.
const KEPT_DAYS: i32 = 30;

/// Note that the archived ones among `sessions` still have to be stopped.
///
/// Not on a user's `dispatch` machine: those pods are their dispatcher's to end.
pub async fn note(pool: &PgPool, sessions: &[String]) {
    let noted = sqlx::query(
        "INSERT INTO owed_stops (session_id, archived_at) \
         SELECT s.id, s.archived_at FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
          WHERE s.id = ANY($1) AND s.status = 'archived' AND s.archived_at IS NOT NULL \
            AND s.adapter_id IS NOT NULL AND m.kind <> 'dispatch' \
         ON CONFLICT (session_id) DO UPDATE SET \
             archived_at = EXCLUDED.archived_at, noted_at = now()",
    )
    .bind(sessions)
    .execute(pool)
    .await;
    if let Err(err) = noted {
        tracing::warn!(?sessions, %err, "a stop that misses its machine will not be repeated");
    }
}

/// Forget the stop of `session_id`: it was sent, or the session goes on.
///
/// Waits for a [`sweep`] that is sending it, so whatever the caller sends next
/// arrives after it.
pub async fn withdraw(pool: &PgPool, session_id: &str) {
    let gone = sqlx::query("DELETE FROM owed_stops WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await;
    if let Err(err) = gone {
        tracing::warn!(%session_id, %err, "an owed stop could not be withdrawn");
    }
}

/// Send every stop that is due and whose machine is connected.
pub async fn sweep<S: SessionsContext>(state: &S) {
    if let Err(err) = send_due(state).await {
        tracing::warn!(%err, "owed stops sweep failed");
    }
}

async fn send_due<S: SessionsContext>(state: &S) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM owed_stops o USING sessions s \
          WHERE s.id = o.session_id \
            AND (s.archived_at IS DISTINCT FROM o.archived_at \
                 OR o.noted_at < now() - make_interval(days => $1))",
    )
    .bind(KEPT_DAYS)
    .execute(state.pool())
    .await?;
    let due: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT o.session_id, s.machine_uuid FROM owed_stops o \
           JOIN sessions s ON s.id = o.session_id \
          WHERE s.machine_uuid IS NOT NULL \
            AND o.noted_at < now() - make_interval(secs => $1) \
          ORDER BY o.noted_at",
    )
    .bind(DUE_AFTER.as_secs_f64())
    .fetch_all(state.pool())
    .await?;
    let mut away = HashSet::new();
    for (session_id, machine) in due {
        if !away.contains(&machine) && !send(state, &session_id).await? {
            away.insert(machine);
        }
    }
    Ok(())
}

/// Whether the machine could be reached. The row stays locked until the
/// command is queued; see [`withdraw`].
async fn send<S: SessionsContext>(state: &S, session_id: &str) -> sqlx::Result<bool> {
    let mut tx = state.pool().begin().await?;
    let adapter: Option<String> = sqlx::query_scalar(
        "SELECT s.adapter_id FROM owed_stops o JOIN sessions s ON s.id = o.session_id \
          WHERE o.session_id = $1 AND s.archived_at = o.archived_at \
            AND s.adapter_id IS NOT NULL \
            FOR UPDATE OF o SKIP LOCKED",
    )
    .bind(session_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(adapter) = adapter else { return Ok(true) };
    if let Err(err) = crate::bus::dispatch(state, session_id, command(&adapter, session_id)).await {
        tracing::debug!(%session_id, %err, "an owed stop waits for its machine");
        return Ok(false);
    }
    sqlx::query("DELETE FROM owed_stops WHERE session_id = $1")
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(%session_id, "stopped an archived session whose machine was away");
    Ok(true)
}

/// A late `Remove` of a claude job could end whoever works in its worktree by
/// now; a `Kill` ends only the session itself, and the heartbeat reconcile
/// removes the job.
fn command(adapter: &str, session_id: &str) -> AdapterCommand {
    let local_id = session_id.to_owned();
    if adapter == "claude-code" {
        return AdapterCommand::Kill { local_id, signal: None };
    }
    AdapterCommand::Remove { local_id, command_id: None, initiator: RemoveInitiator::User }
}
