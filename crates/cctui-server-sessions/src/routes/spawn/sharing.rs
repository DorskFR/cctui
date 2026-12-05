//! Spawning a harness that runs on its machine owner's personal entitlement,
//! for a user who is not that owner.
//!
//! The spawn is refused until the spawner confirms, by sending the target
//! machine in [`SHARING_CONFIRM_HEADER`]. The confirmation is recorded per
//! spawner, machine and machine owner; a different machine or a new owner
//! asks again.

use axum::Json;
use axum::http::StatusCode;
use cctui_proto::api::ApiError;
use cctui_telemetry::db::traced;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::context::SessionsContext;

pub const SHARING_CONFIRM_HEADER: &str = "x-cctui-confirm-sharing";

/// The clause of Antigravity's terms a cross-owner spawn runs into.
pub const ENTITLEMENT_TERMS: &str =
    "sharing, pooling, or reselling individual entitlements across multiple users";

/// Harnesses whose machine login is an individual entitlement.
const PERSONAL_ENTITLEMENT_HARNESSES: &[&str] = &["antigravity"];

type Refusal = (StatusCode, Json<ApiError>);

/// The harness id `adapter_id` resolves to when its login is personal.
#[must_use]
pub fn personal_entitlement_harness(adapter_id: &str) -> Option<String> {
    cctui_proto::adapter::harness_for_adapter(adapter_id)
        .map(|h| h.id)
        .filter(|id| PERSONAL_ENTITLEMENT_HARNESSES.contains(&id.as_str()))
}

/// The harness needing a confirmation when `acting` spawns `adapter_id` on a
/// machine `owner` owns.
#[must_use]
pub fn needs_confirmation(acting: Uuid, owner: Uuid, adapter_id: &str) -> Option<String> {
    if acting == owner {
        return None;
    }
    personal_entitlement_harness(adapter_id)
}

fn unconfirmed(harness: &str) -> Refusal {
    let label =
        cctui_proto::adapter::harness(harness).map_or_else(|| harness.to_owned(), |h| h.label);
    let error = format!(
        "{label} on this machine runs on its owner's own login, and its terms forbid \
         \"{ENTITLEMENT_TERMS}\": using it risks the owner's {label} access being suspended. \
         Resend the spawn with the {SHARING_CONFIRM_HEADER} header naming this machine to \
         confirm."
    );
    (StatusCode::PRECONDITION_REQUIRED, Json(ApiError { error }))
}

fn internal(e: &sqlx::Error) -> Refusal {
    tracing::error!(error = %e, "harness sharing confirmation lookup");
    let error = "could not check the sharing confirmation".to_owned();
    (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiError { error }))
}

/// Refuse a cross-owner spawn of a personal-entitlement harness that has no
/// confirmation recorded for this spawner, machine and owner.
pub async fn refuse_unconfirmed(
    pool: &sqlx::PgPool,
    acting: Uuid,
    machine: Uuid,
    owner: Uuid,
    adapter_id: &str,
) -> Result<(), Refusal> {
    let Some(harness) = needs_confirmation(acting, owner, adapter_id) else { return Ok(()) };
    let confirmed: bool = traced(
        "SELECT EXISTS (SELECT 1 FROM harness_sharing_confirmations \
         WHERE user_id = $1 AND machine_id = $2 AND machine_owner = $3 AND harness = $4)",
        |sql| {
            sqlx::query_scalar(sql)
                .bind(acting)
                .bind(machine)
                .bind(owner)
                .bind(&harness)
                .fetch_one(pool)
        },
    )
    .await
    .map_err(|e| internal(&e))?;
    if confirmed { Ok(()) } else { Err(unconfirmed(&harness)) }
}

/// Record the spawner's confirmation carried by the spawn request.
///
/// `confirmed_machine` must name the machine the request targets; a spawn
/// that needs no confirmation records nothing.
pub async fn confirm<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    req: &cctui_proto::api::SpawnRequest,
    confirmed_machine: Option<&str>,
) -> Result<(), Refusal> {
    record(state, ctx, &req.machine_id, req.adapter_id.as_deref(), confirmed_machine).await
}

/// Record `confirmed_machine`'s confirmation when there is one, then refuse a
/// launch of `adapter_id` on `machine_id` that still needs one.
pub async fn require_confirmed<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    machine_id: &str,
    adapter_id: Option<&str>,
    confirmed_machine: Option<&str>,
) -> Result<(), Refusal> {
    record(state, ctx, machine_id, adapter_id, confirmed_machine).await?;
    let (machine, owner) = state.resolve_spawn_machine(ctx, machine_id).await?;
    let adapter = adapter_id.map(str::trim).unwrap_or_default();
    refuse_unconfirmed(state.pool(), ctx.user_id, machine, owner, adapter).await
}

async fn record<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    machine_id: &str,
    adapter_id: Option<&str>,
    confirmed_machine: Option<&str>,
) -> Result<(), Refusal> {
    let Some(confirmed) = confirmed_machine.map(str::trim) else { return Ok(()) };
    ctx.requires(crate::auth::Scope::Dispatch).map_err(|code| {
        (code, Json(ApiError { error: "spawning needs the dispatch scope".into() }))
    })?;
    let (machine, owner) = state.resolve_spawn_machine(ctx, machine_id).await?;
    if confirmed != machine_id.trim() && confirmed != machine.to_string() {
        let error = format!(
            "the sharing confirmation names machine {confirmed}, but the spawn targets {}",
            machine_id.trim()
        );
        return Err((StatusCode::BAD_REQUEST, Json(ApiError { error })));
    }
    let adapter = adapter_id.map(str::trim).unwrap_or_default();
    let Some(harness) = needs_confirmation(ctx.user_id, owner, adapter) else { return Ok(()) };
    traced(
        "INSERT INTO harness_sharing_confirmations (user_id, machine_id, machine_owner, harness) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (user_id, machine_id, machine_owner, harness) \
         DO UPDATE SET confirmed_at = now()",
        |sql| {
            sqlx::query(sql)
                .bind(ctx.user_id)
                .bind(machine)
                .bind(owner)
                .bind(&harness)
                .execute(state.pool())
        },
    )
    .await
    .map_err(|e| internal(&e))?;
    tracing::info!(
        user = %ctx.user_id,
        %machine,
        %owner,
        %harness,
        "spawner confirmed running on another user's entitlement"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_personal_entitlement_harness_on_someone_elses_machine_needs_confirming() {
        let (me, other) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(needs_confirmation(me, other, "antigravity").as_deref(), Some("antigravity"));
        assert_eq!(needs_confirmation(me, other, " antigravity ").as_deref(), Some("antigravity"));
        assert_eq!(needs_confirmation(me, me, "antigravity"), None);
        for shared in ["claude-code", "codex", "opencode", "gemini", "qwen", "goose", "", "kilo"] {
            assert_eq!(needs_confirmation(me, other, shared), None, "{shared:?}");
        }
    }

    #[test]
    fn the_refusal_quotes_the_terms_and_names_the_header() {
        let (code, Json(ApiError { error })) = unconfirmed("antigravity");
        assert_eq!(code, StatusCode::PRECONDITION_REQUIRED);
        assert!(error.contains(ENTITLEMENT_TERMS), "{error}");
        assert!(error.contains("Antigravity access being suspended"), "{error}");
        assert!(error.contains(SHARING_CONFIRM_HEADER), "{error}");
    }
}
