//! Deletes the sessions of a client key for good, some hours after their last
//! activity: first on the machine, and only when that says done, here.
//!
//! Every step is a row of `session_purges`, so a server that dies between any
//! two of them goes on where it was. Whatever is not certain keeps the session.

use cctui_proto::adapter::{AdapterCommand, PurgeOutcome};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::store::client_purge as store;
use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use crate::context::SessionsContext;
use crate::error::AppError;

pub const PERIOD: std::time::Duration = std::time::Duration::from_mins(5);
/// Deletions a sweep asks machines for, and ones it finishes.
const BATCH: usize = 10;
/// Sessions a sweep looks at to find them.
const SCAN: i64 = 100;
/// The pause after an attempt: doubled from here up to the limit.
const FIRST_PAUSE_MINS: i32 = 5;
const LONGEST_PAUSE_MINS: i32 = 720;
/// How long a session that a person wrote in is left alone before it is read
/// again: that does not change.
const FOREIGN_PAUSE_MINS: i32 = 1440;

pub const DELETING: &str = "this session is being deleted, as its key says";

/// Refuses a message to a session whose files may be going right now.
///
/// Asked after the message is recorded: either this sees the deletion, or the
/// deletion, which looks once more before it is sent, sees the message.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn refuse_while_deleting(pool: &PgPool, session_id: &str) -> Result<(), AppError> {
    if store::under_way(pool, session_id).await? {
        return Err(AppError::conflict(DELETING));
    }
    Ok(())
}

/// One pass over all keys, unless another server is at it.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    if let Err(e) = pass(state).await {
        tracing::error!("deleting the sessions of client keys: {e}");
    }
}

/// `false`: another server holds the lock, and nothing was done.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn pass<S: SessionsContext>(state: &S) -> Result<bool, sqlx::Error> {
    // Freed with the connection, so a server that dies holding it blocks none.
    let mut lock = state.pool().begin().await?;
    let mine: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext('client_session_purge'))")
            .fetch_one(&mut *lock)
            .await?;
    if !mine {
        return Ok(false);
    }
    finish(state).await?;
    withdraw(state.pool()).await?;
    ask(state).await?;
    lock.commit().await?;
    Ok(true)
}

/// Delete here what is gone on its machine.
#[tracing::instrument(target = "otel", skip_all)]
async fn finish<S: SessionsContext>(state: &S) -> Result<(), sqlx::Error> {
    let ready: Vec<String> = sqlx::query_scalar(
        "SELECT session_id FROM session_purges WHERE state = 'machine_done' \
           AND next_try_at <= now() ORDER BY next_try_at LIMIT $1",
    )
    .bind(i64::try_from(BATCH).unwrap_or(i64::MAX))
    .fetch_all(state.pool())
    .await?;
    for id in ready {
        if let Err(e) = finish_one(state, &id).await {
            set_aside(state.pool(), &id, e).await?;
        }
    }
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all)]
async fn finish_one<S: SessionsContext>(state: &S, id: &str) -> Result<(), sqlx::Error> {
    match stays(state.pool(), id).await? {
        Some(why) => hold(state.pool(), id, &why).await,
        None => delete(state, id).await,
    }
}

/// One session the database will not let through must not stop the others: it
/// waits, and says so. An error of the connection itself ends the pass.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn set_aside(pool: &PgPool, id: &str, error: sqlx::Error) -> Result<(), sqlx::Error> {
    if error.as_database_error().is_none() {
        return Err(error);
    }
    tracing::error!(session_id = %id, "session of a client key not deleted: {error}");
    hold(pool, id, "failed").await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn delete<S: SessionsContext>(state: &S, id: &str) -> Result<(), sqlx::Error> {
    let counts: Result<serde_json::Value, _> =
        sqlx::query_scalar("SELECT purge_session($1)").bind(id).fetch_one(state.pool()).await;
    let counts = match counts {
        Ok(counts) => counts,
        // The function said no: something changed since it was looked at.
        Err(e)
            if e.as_database_error().and_then(sqlx::error::DatabaseError::code).as_deref()
                == Some("P0001") =>
        {
            tracing::warn!(session_id = %id, "session kept: {e}");
            return hold(state.pool(), id, "changed").await;
        }
        Err(e) => return Err(e),
    };
    tracing::info!(session_id = %id, %counts, "session of a client key deleted");
    state.registry().write().await.deregister(id);
    state.bus().publish_server(ServerEvent::SessionDeregistered { session_id: id.to_owned() });
    Ok(())
}

/// Its files are gone and it stays here all the same, until that changes.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn hold(pool: &PgPool, id: &str, why: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_purges SET reason = $2, next_try_at = now() + interval '1 hour' \
          WHERE session_id = $1",
    )
    .bind(id)
    .bind(why)
    .execute(pool)
    .await
    .map(drop)
}

/// Forget a deletion the machine has not done when its session is not due any
/// more. Not before the command is long past its time: its answer may be on
/// the way.
#[tracing::instrument(target = "otel", skip_all)]
async fn withdraw(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM session_purges WHERE state IN ('asked', 'kept') \
           AND sent_at < now() - make_interval(secs => 5 * $1) \
           AND session_purge_blocker(session_id) IS NOT NULL",
    )
    .bind(f64::from(store::COMMAND_SECS))
    .execute(pool)
    .await
    .map(drop)
}

/// Why `id` may not go, asked of everything there is to ask.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn stays(pool: &PgPool, id: &str) -> Result<Option<String>, sqlx::Error> {
    let (blocker, offspring): (Option<String>, bool) = sqlx::query_as(
        "SELECT session_purge_blocker($1), EXISTS (SELECT 1 FROM session_offspring($1))",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    if blocker.is_some() {
        return Ok(blocker);
    }
    if offspring {
        return Ok(Some("offspring".to_owned()));
    }
    Ok(store::has_foreign_turn(pool, id).await?.then(|| "person_wrote".to_owned()))
}

/// Tell machines to delete what is due, the ones never asked first.
#[tracing::instrument(target = "otel", skip_all)]
async fn ask<S: SessionsContext>(state: &S) -> Result<(), sqlx::Error> {
    let due: Vec<String> = sqlx::query_scalar(
        "SELECT s.id FROM client_keys c \
           JOIN client_sessions cs ON cs.key_id = c.key_id \
           JOIN sessions s ON s.id = cs.session_id \
           JOIN machines m ON m.id = c.machine_id AND m.session_purge \
           LEFT JOIN session_purges p ON p.session_id = s.id \
          WHERE c.delete_after_hours IS NOT NULL AND c.purge_armed_at IS NOT NULL \
            AND s.registered_at < now() - make_interval(hours => c.delete_after_hours) \
            AND (p.session_id IS NULL OR p.state <> 'machine_done' AND p.next_try_at <= now()) \
            AND session_purge_blocker(s.id) IS NULL \
            AND NOT EXISTS (SELECT 1 FROM session_offspring(s.id)) \
          ORDER BY p.next_try_at NULLS FIRST, s.registered_at LIMIT $1",
    )
    .bind(SCAN)
    .fetch_all(state.pool())
    .await?;
    let mut asked = 0;
    for id in due {
        if asked == BATCH {
            break;
        }
        match ask_one(state, &id).await {
            Ok(sent) => asked += usize::from(sent),
            Err(e) => set_aside(state.pool(), &id, e).await?,
        }
    }
    Ok(())
}

/// Note the deletion of `id`, look once more, and send it to the machine.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn ask_one<S: SessionsContext>(state: &S, id: &str) -> Result<bool, sqlx::Error> {
    let pool = state.pool();
    let command_id = Uuid::new_v4();
    let noted: Option<(String, i64)> = sqlx::query_as(
        "WITH noted AS (INSERT INTO session_purges AS p \
             (session_id, key_id, machine_id, state, command_id, next_try_at) \
           SELECT cs.session_id, c.key_id, c.machine_id, 'asked', $2, \
                  now() + make_interval(mins => $3) \
             FROM client_sessions cs JOIN client_keys c ON c.key_id = cs.key_id \
            WHERE cs.session_id = $1 \
           ON CONFLICT (session_id) DO UPDATE SET state = 'asked', command_id = $2, \
             reason = NULL, attempts = p.attempts + 1, sent_at = now(), \
             first_asked_at = CASE WHEN p.state = 'kept' THEN now() ELSE p.first_asked_at END, \
             next_try_at = now() + make_interval(mins => \
               LEAST($3 * power(2, LEAST(p.attempts, 20))::bigint, $4)::int) \
             WHERE p.state <> 'machine_done' \
           RETURNING 1) \
         SELECT s.working_dir, s.transcript_offset FROM sessions s \
          WHERE s.id = $1 AND EXISTS (SELECT 1 FROM noted)",
    )
    .bind(id)
    .bind(command_id)
    .bind(FIRST_PAUSE_MINS)
    .bind(LONGEST_PAUSE_MINS)
    .fetch_optional(pool)
    .await?;
    let Some((working_dir, seen)) = noted else { return Ok(false) };
    match stays(pool, id).await?.as_deref() {
        None => {}
        Some("person_wrote") => {
            keep(pool, id, command_id, "person_wrote", FOREIGN_PAUSE_MINS).await?;
            return Ok(false);
        }
        Some(_) => {
            forget(pool, id, command_id).await?;
            return Ok(false);
        }
    }
    let hours: Option<i32> = sqlx::query_scalar(
        "SELECT c.delete_after_hours FROM client_sessions cs \
           JOIN client_keys c ON c.key_id = cs.key_id WHERE cs.session_id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .flatten();
    let Some(hours) = hours.and_then(|h| u64::try_from(h).ok()) else {
        forget(pool, id, command_id).await?;
        return Ok(false);
    };
    let command = AdapterCommand::Purge {
        local_id: id.to_owned(),
        command_id,
        working_dir,
        quiet_secs: hours * 3600,
        seen_bytes: u64::try_from(seen).unwrap_or(0),
        expires_at: Utc::now() + chrono::Duration::seconds(i64::from(store::COMMAND_SECS)),
    };
    if let Err(e) = crate::bus::dispatch(state, id, command).await {
        tracing::info!(session_id = %id, "the machine was not told to delete the session: {e}");
        if matches!(e, crate::bus::BusError::NoDaemon(_)) {
            // It has nothing to answer: messages need not wait for it.
            sqlx::query(
                "UPDATE session_purges SET sent_at = to_timestamp(0) \
                  WHERE session_id = $1 AND command_id = $2",
            )
            .bind(id)
            .bind(command_id)
            .execute(pool)
            .await?;
        }
    }
    Ok(true)
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn forget(pool: &PgPool, id: &str, command_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM session_purges WHERE session_id = $1 AND command_id = $2")
        .bind(id)
        .bind(command_id)
        .execute(pool)
        .await
        .map(drop)
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
async fn keep(
    pool: &PgPool,
    id: &str,
    command_id: Uuid,
    why: &str,
    pause_mins: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE session_purges SET state = 'kept', reason = $3, answered_at = now(), \
            sent_at = to_timestamp(0), \
            next_try_at = GREATEST(next_try_at, now() + make_interval(mins => $4)) \
          WHERE session_id = $1 AND command_id = $2 AND state = 'asked'",
    )
    .bind(id)
    .bind(command_id)
    .bind(why)
    .bind(pause_mins)
    .execute(pool)
    .await
    .map(drop)
}

/// What the machine says came of a deletion. Only its own sessions count.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id, machine_id = %machine_id))]
pub async fn answered(
    pool: &PgPool,
    machine_id: Uuid,
    id: &str,
    command_id: Uuid,
    outcome: PurgeOutcome,
) -> Result<(), sqlx::Error> {
    let (files, bytes) = match outcome {
        PurgeOutcome::Done { files, bytes } => (files, bytes),
        PurgeOutcome::Kept { why } => {
            let owned: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM session_purges \
                  WHERE session_id = $1 AND machine_id = $2)",
            )
            .bind(id)
            .bind(machine_id)
            .fetch_one(pool)
            .await?;
            if owned {
                keep(pool, id, command_id, why.as_str(), 0).await?;
            }
            return Ok(());
        }
    };
    // Whichever command it answers: gone is gone. A row that was withdrawn
    // meanwhile comes back, so that the session is not left half unnoticed.
    let small = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let done = sqlx::query(
        "INSERT INTO session_purges AS p (session_id, key_id, machine_id, state, command_id, \
             next_try_at, answered_at, files, bytes) \
         SELECT cs.session_id, c.key_id, $2, 'machine_done', $3, now(), now(), $4, $5 \
           FROM client_sessions cs JOIN client_keys c ON c.key_id = cs.key_id AND c.machine_id = $2 \
           JOIN sessions s ON s.id = cs.session_id AND s.machine_uuid = $2 \
          WHERE cs.session_id = $1 \
         ON CONFLICT (session_id) DO UPDATE SET state = 'machine_done', reason = NULL, \
             next_try_at = now(), answered_at = now(), files = $4, bytes = $5 \
          WHERE p.machine_id = $2",
    )
    .bind(id)
    .bind(machine_id)
    .bind(command_id)
    .bind(small(files))
    .bind(small(bytes))
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        tracing::warn!(session_id = %id, %machine_id, "a deletion nobody asked this machine for");
    }
    Ok(())
}
