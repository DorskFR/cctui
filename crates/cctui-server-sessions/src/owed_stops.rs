//! Stops of archived sessions that have not reached their machine.
//!
//! A person's archive notes what it has to stop, and the note goes once the
//! command is on its way. [`sweep`] sends what is left when the machine is back.
//!
//! A late stop must not end a session somebody goes on with, and nothing here
//! says when an event that arrives late took place. So only a session nobody
//! but cctui can type into is owed one, see [`note`]. It is void once its archive is
//! gone, once the session is woken, and once a person's message was stored
//! after the archive; [`BACKLOG`] gives such a message the time to arrive. What
//! another session or a room sent says nothing: neither writes to an archived one.

use std::collections::HashSet;
use std::time::Duration;

use cctui_proto::adapter::AdapterCommand;
use sqlx::PgPool;
use uuid::Uuid;

use crate::context::SessionsContext;

/// How long a machine is back before it is told: past the undo window, and long
/// enough for what its daemon had queued.
const BACKLOG: Duration = Duration::from_mins(1);

/// A machine heard from within this time is there: three heartbeats.
const HEARD_WITHIN: Duration = Duration::from_secs(90);

/// A machine away for longer is not coming back to the same agents.
const KEPT_DAYS: i32 = 30;

/// SQL: a person's message to session `s` was stored after it was archived.
macro_rules! gone_on {
    () => {
        "EXISTS (SELECT 1 FROM stream_events e \
                  WHERE e.session_id = s.id AND e.event_type = 'message' \
                    AND e.created_at > s.archived_at \
                    AND (e.payload->>'role' = 'user' OR e.payload->>'type' = 'userMessage') \
                    AND COALESCE(e.payload->>'text', e.payload#>>'{content,0,text}', '') \
                        !~ '^[[:space:]]*<(cctui-peer-message|cross-session-message|cctui-room)[ >]')"
    };
}

/// Note that the archived ones among `sessions` still have to be stopped.
///
/// Left out are those a person can go on with at the terminal: every Claude Code
/// session, whose jobs cctui started the heartbeat removes, and a Codex thread
/// cctui only watches. So are the pods of a `dispatch` machine, which are their
/// dispatcher's to end.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn note(pool: &PgPool, sessions: &[String]) {
    let noted = sqlx::query(
        "INSERT INTO owed_stops (session_id, archived_at) \
         SELECT s.id, s.archived_at FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
          WHERE s.id = ANY($1) AND s.status = 'archived' AND s.archived_at IS NOT NULL \
            AND m.kind <> 'dispatch' AND s.adapter_id <> 'claude-code' \
            AND (s.adapter_id <> 'codex' OR s.metadata->>'source' = 'codex-app-server') \
         ON CONFLICT (session_id) DO UPDATE SET \
             archived_at = EXCLUDED.archived_at, noted_at = now(), reachable_since = NULL",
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
/// arrives after it. Whether there was one.
pub async fn withdraw(pool: &PgPool, session_id: &str) -> bool {
    let gone = sqlx::query("DELETE FROM owed_stops WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await;
    match gone {
        Ok(done) => done.rows_affected() > 0,
        Err(err) => {
            tracing::warn!(%session_id, %err, "an owed stop could not be withdrawn");
            false
        }
    }
}

/// The daemon of `machine` has just connected: what it queued while it was away
/// arrives from now on, so [`BACKLOG`] starts again.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn machine_back(pool: &PgPool, machine: Uuid) {
    if let Err(err) = put_off(pool, machine).await {
        tracing::warn!(%machine, %err, "owed stops may meet the machine's backlog");
    }
}

async fn put_off(pool: &PgPool, machine: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE owed_stops o SET reachable_since = now() FROM sessions s \
          WHERE s.id = o.session_id AND s.machine_uuid = $1 AND o.reachable_since IS NOT NULL",
    )
    .bind(machine)
    .execute(pool)
    .await
    .map(drop)
}

/// Send every stop that is due and whose machine is connected.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    if let Err(err) = send_due(state).await {
        tracing::warn!(%err, "owed stops sweep failed");
    }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn send_due<S: SessionsContext>(state: &S) -> sqlx::Result<()> {
    sqlx::query(concat!(
        "DELETE FROM owed_stops o USING sessions s \
          WHERE s.id = o.session_id \
            AND (s.archived_at IS DISTINCT FROM o.archived_at \
                 OR o.noted_at < now() - make_interval(days => $1) OR ",
        gone_on!(),
        ")"
    ))
    .bind(KEPT_DAYS)
    .execute(state.pool())
    .await?;
    sqlx::query(
        "WITH heard AS ( \
             SELECT s.id, COALESCE(m.last_seen_at > now() - make_interval(secs => $1), false) AS here \
               FROM owed_stops o JOIN sessions s ON s.id = o.session_id \
               LEFT JOIN machines m ON m.id = s.machine_uuid) \
         UPDATE owed_stops o SET reachable_since = CASE WHEN heard.here THEN now() END \
           FROM heard \
          WHERE heard.id = o.session_id AND heard.here = (o.reachable_since IS NULL)",
    )
    .bind(HEARD_WITHIN.as_secs_f64())
    .execute(state.pool())
    .await?;
    let due: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT o.session_id, s.machine_uuid FROM owed_stops o \
           JOIN sessions s ON s.id = o.session_id \
          WHERE s.machine_uuid IS NOT NULL \
            AND o.reachable_since < now() - make_interval(secs => $1) \
          ORDER BY o.noted_at",
    )
    .bind(BACKLOG.as_secs_f64())
    .fetch_all(state.pool())
    .await?;
    let mut away = HashSet::new();
    for (session_id, machine) in due {
        if !away.contains(&machine) && !send(state, &session_id).await? {
            away.insert(machine);
            // The other servers need not find out for themselves.
            put_off(state.pool(), machine).await?;
        }
    }
    Ok(())
}

/// Whether the machine could be reached. The row stays locked until the
/// command is queued; see [`withdraw`].
///
/// A `Kill` ends the session's own process and leaves its worktree and its
/// thread alone, which somebody may be using by now.
async fn send<S: SessionsContext>(state: &S, session_id: &str) -> sqlx::Result<bool> {
    let mut tx = state.pool().begin().await?;
    let owed: Option<String> = sqlx::query_scalar(concat!(
        "SELECT o.session_id FROM owed_stops o JOIN sessions s ON s.id = o.session_id \
          WHERE o.session_id = $1 AND s.archived_at = o.archived_at AND NOT ",
        gone_on!(),
        " FOR UPDATE OF o SKIP LOCKED"
    ))
    .bind(session_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(local_id) = owed else { return Ok(true) };
    let stop = AdapterCommand::Kill { local_id, signal: None };
    if let Err(err) = crate::bus::dispatch(state, session_id, stop).await {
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
