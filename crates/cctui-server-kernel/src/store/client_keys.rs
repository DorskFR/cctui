//! Keys of kind `client`: what each is bound to and the sessions it started.

use std::collections::HashMap;

use cctui_proto::api::admin::ClientKeyInfo;
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use crate::auth::ClientGrant;

/// The `auth_keys.kind` of a program's key.
pub const CLIENT_KIND: &str = "client";

/// The binding of `key_id`; `None` unless its profile and machine are still
/// there, both belong to the key's owner, and the key expires.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn grant(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
) -> Result<Option<ClientGrant>, sqlx::Error> {
    let row: Option<(Option<String>, Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT k.label, c.profile_id, c.machine_id, c.working_dir \
           FROM client_keys c \
           JOIN auth_keys k ON k.id = c.key_id AND k.kind = 'client' \
                AND k.expires_at IS NOT NULL \
           JOIN session_profiles p ON p.id = c.profile_id AND p.user_id = k.user_id \
           JOIN machines m ON m.id = c.machine_id AND m.user_id = k.user_id \
                AND m.revoked_at IS NULL AND m.deleted_at IS NULL \
          WHERE c.key_id = $1",
    )
    .bind(key_id)
    .fetch_optional(exec)
    .await?;
    Ok(row.map(|(label, profile_id, machine_id, working_dir)| ClientGrant {
        key_id,
        label,
        profile_id,
        machine_id,
        working_dir,
    }))
}

/// What a client key may have besides its binding.
#[derive(Debug, Clone, Copy, Default)]
pub struct Extras<'a> {
    pub allowed_tools: &'a [String],
    pub delete_after_hours: Option<i32>,
}

/// Bind the just registered key `key_id`. `false`, with nothing written, when
/// the profile or the machine is not `owner`'s or not one to start sessions on.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id, user_id = %owner))]
pub async fn bind(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
    owner: Uuid,
    profile_id: Uuid,
    machine_id: Uuid,
    working_dir: &str,
    extras: Extras<'_>,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO client_keys \
           (key_id, profile_id, machine_id, working_dir, allowed_tools, delete_after_hours) \
         SELECT $1, p.id, m.id, $5, $6, $7 FROM session_profiles p, machines m \
          WHERE p.id = $3 AND p.user_id = $2 AND m.id = $4 AND m.user_id = $2 \
            AND m.revoked_at IS NULL AND m.deleted_at IS NULL \
            AND m.kind NOT IN ('dispatch', 'ephemeral')",
    )
    .bind(key_id)
    .bind(owner)
    .bind(profile_id)
    .bind(machine_id)
    .bind(working_dir)
    .bind(extras.allowed_tools)
    .bind(extras.delete_after_hours)
    .execute(exec)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Set the hours after which the sessions of a client key of `owner` are
/// deleted. `false`: there is no such key. A trigger takes the confirmation
/// back when the value changes.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn set_delete_after(
    exec: impl PgExecutor<'_>,
    owner: Uuid,
    key_id: Uuid,
    hours: Option<i32>,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE client_keys c SET delete_after_hours = $3 FROM auth_keys k \
          WHERE c.key_id = $2 AND k.id = c.key_id AND k.user_id = $1 AND k.revoked_at IS NULL",
    )
    .bind(owner)
    .bind(key_id)
    .bind(hours)
    .execute(exec)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// Confirm that deletion for exactly `hours`; `false` when the key has others.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn confirm_delete_after(
    exec: impl PgExecutor<'_>,
    owner: Uuid,
    key_id: Uuid,
    hours: i32,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE client_keys c SET purge_armed_at = COALESCE(c.purge_armed_at, now()) \
           FROM auth_keys k \
          WHERE c.key_id = $2 AND k.id = c.key_id AND k.user_id = $1 AND k.revoked_at IS NULL \
            AND c.delete_after_hours = $3",
    )
    .bind(owner)
    .bind(key_id)
    .bind(hours)
    .execute(exec)
    .await
    .map(|done| done.rows_affected() == 1)
}

/// What each client key of `owner` is bound to, by key id.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
pub async fn infos(
    exec: impl PgExecutor<'_>,
    owner: Uuid,
) -> Result<HashMap<Uuid, ClientKeyInfo>, sqlx::Error> {
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        Uuid,
        Uuid,
        String,
        Uuid,
        String,
        String,
        bool,
        Vec<String>,
        Option<i32>,
        bool,
    )> = sqlx::query_as(
        "SELECT c.key_id, c.profile_id, p.name, c.machine_id, COALESCE(m.display_name, m.name), \
                c.working_dir, m.revoked_at IS NULL AND m.deleted_at IS NULL \
                    AND m.user_id = k.user_id AND p.user_id = k.user_id, \
                c.allowed_tools, c.delete_after_hours, c.purge_armed_at IS NOT NULL \
           FROM client_keys c \
           JOIN auth_keys k ON k.id = c.key_id \
           JOIN session_profiles p ON p.id = c.profile_id \
           JOIN machines m ON m.id = c.machine_id \
          WHERE k.user_id = $1",
    )
    .bind(owner)
    .fetch_all(exec)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let (
                key,
                profile_id,
                profile_name,
                machine_id,
                machine_name,
                working_dir,
                usable,
                tools,
                hours,
                armed,
            ) = row;
            let info = ClientKeyInfo {
                profile_id,
                profile_name,
                machine_id,
                machine_name,
                working_dir,
                usable,
                allowed_tools: tools,
                delete_after_hours: hours.and_then(|h| u32::try_from(h).ok()),
                delete_confirmed: armed,
            };
            (key, info)
        })
        .collect())
}

/// Whether `key_id` started `session_id`, or a session it carries on.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id, session_id = %session_id))]
pub async fn owns(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
    session_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM client_sessions WHERE session_id = $1 AND key_id = $2)",
    )
    .bind(session_id)
    .bind(key_id)
    .fetch_one(exec)
    .await
}

/// The tools `session_id` uses without asking, because a living client key
/// started it and names them.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn allowed_tools(
    exec: impl PgExecutor<'_>,
    session_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let tools: Option<Vec<String>> = sqlx::query_scalar(
        "SELECT c.allowed_tools FROM client_sessions s \
           JOIN client_keys c ON c.key_id = s.key_id \
           JOIN auth_keys k ON k.id = c.key_id AND k.kind = 'client' \
          WHERE s.session_id = $1 AND k.revoked_at IS NULL AND k.expires_at > now()",
    )
    .bind(session_id)
    .fetch_optional(exec)
    .await?;
    Ok(tools.unwrap_or_default())
}

/// The client key that started `session_id`, with its label.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn starter(
    exec: impl PgExecutor<'_>,
    session_id: &str,
) -> Result<Option<(Uuid, Option<String>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT k.id, k.label FROM client_sessions s JOIN auth_keys k ON k.id = s.key_id \
          WHERE s.session_id = $1",
    )
    .bind(session_id)
    .fetch_optional(exec)
    .await
}

/// Record that `key_id` starts the session launched as `spawn_key`, all of
/// whose messages are recorded from now on.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn record(
    exec: impl PgExecutor<'_>,
    key_id: Uuid,
    spawn_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO client_sessions (session_id, key_id, sends_recorded) VALUES ($1, $2, TRUE)",
    )
    .bind(spawn_key)
    .bind(key_id)
    .execute(exec)
    .await
    .map(|_| ())
}

/// Give the key of a session the follow-up launched as `spawn_key` under
/// `command_id`, on the key's own machine.
///
/// Only a follow-up the server runs has an operation under its command: one a
/// person fills in by hand may start with other rights than the key's.
/// Best-effort: a lost row costs the key the new session.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn follow(pool: &PgPool, spawn_key: &str, command_id: Uuid, machine_id: Uuid) {
    let done = sqlx::query(
        "INSERT INTO client_sessions (session_id, key_id) \
         SELECT $1, s.key_id FROM session_followup_ops o \
           JOIN client_sessions s ON s.session_id = o.source_session_id \
           JOIN client_keys c ON c.key_id = s.key_id AND c.machine_id = $3 \
          WHERE o.command_id = $2 LIMIT 1 \
         ON CONFLICT (session_id) DO NOTHING",
    )
    .bind(spawn_key)
    .bind(command_id)
    .bind(machine_id)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%spawn_key, error = %e, "the client key does not get its follow-up");
        return;
    }
    if let Err(e) = super::client_purge::carry_on(pool, spawn_key, command_id).await {
        tracing::warn!(%spawn_key, error = %e, "the follow-up is never deleted with its key's others");
    }
}

/// A harness registers under an id of its own: hand it the key of the launch.
///
/// Call it before the session's row is written. An id that is in use already is
/// never handed over, so a daemon cannot give a key somebody else's session.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn claim(pool: &PgPool, session_id: &str, spawn_key: &str, machine_id: Uuid) {
    if session_id == spawn_key {
        return;
    }
    let done = sqlx::query(
        "WITH mine AS (INSERT INTO client_sessions (session_id, key_id, sends_recorded, person_at) \
         SELECT $1, s.key_id, s.sends_recorded, s.person_at FROM client_sessions s \
           JOIN client_keys c ON c.key_id = s.key_id AND c.machine_id = $3 \
          WHERE s.session_id = $2 AND NOT EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
         ON CONFLICT (session_id) DO NOTHING RETURNING session_id) \
         UPDATE client_messages SET session_id = $1 \
          WHERE session_id = $2 AND EXISTS (SELECT 1 FROM mine)",
    )
    .bind(session_id)
    .bind(spawn_key)
    .bind(machine_id)
    .execute(pool)
    .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "the client key does not get its session");
    }
}

/// Whether `session_id` was started by a client key that is still good and is
/// bound to exactly `folder`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn trusts_folder(
    pool: &PgPool,
    session_id: &str,
    folder: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM client_sessions s \
           JOIN client_keys c ON c.key_id = s.key_id \
           JOIN auth_keys k ON k.id = s.key_id JOIN users u ON u.id = k.user_id \
          WHERE s.session_id = $1 AND c.working_dir = $2 AND ",
        crate::live_key_sql!(),
        ")",
    ))
    .bind(session_id)
    .bind(folder)
    .fetch_one(pool)
    .await
}
