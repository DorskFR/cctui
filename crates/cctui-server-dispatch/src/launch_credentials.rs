//! Ownership checks and durable capabilities for daemon launch credential pulls.
use crate::context::DispatchCore;
use crate::hooks::DispatchSessions;
use crate::store::dispatch_policies;
use cctui_server_kernel::store::spawn_capabilities;
use cctui_telemetry::db::traced;
use uuid::Uuid;

pub trait LaunchCredentialsContext: Sync {
    fn launch_state(&self) -> &(impl DispatchCore + DispatchSessions);
    fn default_spawn_capability(
        &self,
    ) -> impl std::future::Future<Output = cctui_proto::api::SpawnCapability> + Send;
}

/// Check whether a daemon may resolve a session's gateway credentials.
///
/// The row belongs to `user_id`, and to `machine_id` when it names a machine. A NULL owner is
/// foreign. An `archived` session is parked and never relaunched, so it mints
/// nothing — unlike `ended`, which the caller un-sticks.
///
/// A MISSING row is the spawn-time race before register, and is allowed only
/// while nothing yet contradicts the caller: a token already minted for another
/// user means this id belongs to that user's session, and a machine key that
/// knows the id is not thereby entitled to its credential.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn gateway_env_allowed(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    machine_id: Uuid,
    session_id: &str,
) -> Result<bool, sqlx::Error> {
    let row: Option<(Option<Uuid>, Option<Uuid>, Option<String>)> =
        traced("SELECT user_id, machine_uuid, status FROM sessions WHERE id = $1", |sql| {
            sqlx::query_as(sql).bind(session_id).fetch_optional(pool)
        })
        .await?;
    let Some((owner, machine, status)) = row else {
        let foreign_token: bool = traced(
            "SELECT EXISTS (SELECT 1 FROM session_tokens \
                             WHERE session_id = $1 AND user_id IS NOT NULL AND user_id <> $2)",
            |sql| sqlx::query_scalar(sql).bind(session_id).bind(user_id).fetch_one(pool),
        )
        .await?;
        return Ok(!foreign_token);
    };
    Ok(owner == Some(user_id)
        && machine.is_none_or(|m| m == machine_id)
        && status.as_deref() != Some("archived"))
}

/// The session's `CctuiAgent` capability, as recorded by the spawn/dispatch that
/// launched it.
///
/// The launch pull and the spawn check both answer from here, so the tool a
/// session is shown is the tool it may use.
///
/// Read from the durable table on every call, never from a per-process cache:
/// another replica may have granted, narrowed or re-keyed the row since. A
/// session nobody granted anything (an adopted native session, an undeclared
/// dispatch, one whose row a past teardown deleted) gets the machine default.
/// Only a lookup failure yields `None`, so the spawn check stays fail-closed.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn spawn_capability_for(
    state: &impl LaunchCredentialsContext,
    session_id: &str,
) -> Option<cctui_proto::api::SpawnCapability> {
    match spawn_capabilities::get(state.launch_state().pool(), session_id).await {
        Ok(Some(cap)) => Some(cap),
        Ok(None) => grant_default(state, session_id).await,
        Err(e) => {
            tracing::error!(
                %session_id,
                error = %e,
                "spawn-capability lookup failed — CctuiAgent will be withheld from this session"
            );
            None
        }
    }
}

/// The default grant for a session launched without one. It carries no mode
/// ceiling: spawn-child then caps children at the session's live
/// `permission_mode`. A policy-bound owner's session and one a client key
/// started may spawn no children; a failed lookup of either withholds the tool.
///
/// Persisted only if still absent: a grant another replica recorded in the
/// meantime wins over this default. A persist failure still serves the default.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn grant_default(
    state: &impl LaunchCredentialsContext,
    session_id: &str,
) -> Option<cctui_proto::api::SpawnCapability> {
    let pool = state.launch_state().pool();
    match cctui_server_kernel::store::client_keys::starter(pool, session_id).await {
        Ok(None) => {}
        Ok(Some(_)) => return Some(cctui_proto::api::SpawnCapability::none()),
        Err(e) => {
            tracing::error!(%session_id, error = %e, "client key lookup failed: no CctuiAgent");
            return None;
        }
    }
    let mut cap = state.default_spawn_capability().await;
    match dispatch_policies::session_is_policy_bound(state.launch_state().pool(), session_id).await
    {
        Ok(false) => {}
        Ok(true) => cap.max_children = Some(0),
        Err(e) => {
            tracing::error!(
                %session_id,
                error = %e,
                "dispatch policy lookup failed — CctuiAgent will be withheld from this session"
            );
            return None;
        }
    }
    match insert_if_absent(state.launch_state().pool(), session_id, &cap).await {
        Ok(stored) => Some(stored),
        Err(e) => {
            tracing::error!(%session_id, error = %e, "default spawn-capability persist failed");
            Some(cap)
        }
    }
}

/// Store `cap` unless a row exists, and return whichever row is now stored.
async fn insert_if_absent(
    pool: &sqlx::PgPool,
    session_id: &str,
    cap: &cctui_proto::api::SpawnCapability,
) -> Result<cctui_proto::api::SpawnCapability, sqlx::Error> {
    let json = serde_json::to_value(cap).unwrap_or(serde_json::Value::Null);
    traced(
        "INSERT INTO session_spawn_capabilities (session_id, capability) VALUES ($1, $2) \
         ON CONFLICT (session_id) DO NOTHING",
        |sql| sqlx::query(sql).bind(session_id).bind(json).execute(pool),
    )
    .await?;
    Ok(spawn_capabilities::get(pool, session_id).await?.unwrap_or_else(|| cap.clone()))
}

/// A foreign session is unknown rather than invalid: false would trigger a destructive worker heal.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %user_id, session_id = %session_id)
)]
pub async fn token_valid(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    session_id: &str,
    hash: &str,
) -> Result<Option<bool>, sqlx::Error> {
    // Only answer for sessions
    // owned by the machine's user. A foreign session 404s — NOT `valid:false`,
    // which would trigger a destructive kill + cold-resume daemon-side.
    let owner: Option<Uuid> = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
        .bind(session_id)
        .fetch_optional(pool)
        .await?;
    if owner.is_some_and(|o| o != user_id) {
        return Ok(None);
    }

    // Valid = a live token row with this hash, scoped to this session, that
    // still joins a live account (same join semantics as the gateway's
    // `resolve_account`, but by hash equality — the daemon sends the sha256
    // hex of the token it launched the worker with, never the token itself).
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM session_tokens t JOIN account_providers a ON a.id = t.account_id
            WHERE t.token_hash = $1 AND t.session_id = $2 AND t.revoked_at IS NULL
              AND (t.expires_at IS NULL OR t.expires_at > now())
         )",
    )
    .bind(hash)
    .bind(session_id)
    .fetch_one(pool)
    .await?;
    Ok(Some(valid))
}
