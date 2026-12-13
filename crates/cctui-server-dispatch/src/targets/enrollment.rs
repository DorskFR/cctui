use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::context::DispatchCore;
use cctui_server_kernel::auth::{AuthContext, Scope, machine_token, mint_secret, sha256_hex};
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::{Enrollee, Grant};

#[derive(Deserialize)]
pub struct EnrollRequest {
    pub hostname: String,
    #[serde(default, rename = "os")]
    pub os: Option<String>,
    #[serde(default, rename = "arch")]
    pub arch: Option<String>,
    /// Machine kind: `persistent` (a real dev-machine daemon, the
    /// default) or `ephemeral` (a dispatch/worker pod — one machine per
    /// dispatched session). Ephemeral machines are hidden from the New-session
    /// picker and reaped once they go stale. Unknown values fall back to
    /// `persistent`.
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Serialize)]
pub struct EnrollResponse {
    pub machine_id: Uuid,
    pub machine_key: String,
    pub server_version: &'static str,
    pub expires_at: Option<DateTime<Utc>>,
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "enroll", user_id = %ctx.user_id),
)]
pub async fn enroll<S: DispatchCore>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    headers: HeaderMap,
    Json(req): Json<EnrollRequest>,
) -> Result<Json<EnrollResponse>, AppError> {
    ctx.requires(Scope::Enroll).map_err(|s| AppError::new(s, ENROLL_REQUIRED))?;
    let user_id = ctx.user_id;

    if req.hostname.trim().is_empty() {
        return Err(AppError::new(StatusCode::BAD_REQUEST, "hostname required"));
    }

    // Only `ephemeral` is honoured as a non-default; anything else (including a
    // missing field, for older daemons) stays `persistent`.
    let kind = match req.kind.as_deref() {
        Some("ephemeral") => "ephemeral",
        _ => "persistent",
    };
    let credential = credential_hash(&headers)?;
    let enroller = Enroller { ctx: &ctx, credential: &credential };
    let (machine_id, token, expires_at) =
        enroll_machine(state.pool(), &enroller, &req.hostname, kind).await?;
    cctui_server_kernel::events::record(
        state.pool(),
        state.bus(),
        cctui_server_kernel::events::Event::new(
            cctui_server_kernel::events::kind::MACHINE_ENROLLED,
            cctui_server_kernel::events::Actor::User(user_id),
        )
        .machine(machine_id)
        .user(user_id)
        .detail(serde_json::json!({ "hostname": req.hostname, "machine_kind": kind })),
    );

    tracing::info!(
        user_id = %user_id,
        machine_id = %machine_id,
        hostname = %req.hostname,
        kind,
        ?expires_at,
        "machine enrolled"
    );

    Ok(Json(EnrollResponse {
        machine_id,
        machine_key: token,
        server_version: env!("CARGO_PKG_VERSION"),
        expires_at,
    }))
}

/// Who is enrolling: the authenticated context and the hash of the credential
/// it presented.
pub(crate) struct Enroller<'a> {
    pub(crate) ctx: &'a AuthContext,
    pub(crate) credential: &'a str,
}

pub(crate) fn credential_hash(headers: &HeaderMap) -> Result<String, AppError> {
    cctui_server_kernel::auth::bearer_or_cookie(headers)
        .map(|token| sha256_hex(&token))
        .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "no credential presented"))
}

pub(crate) const ENROLL_REQUIRED: &str = "enrolling needs a person's key holding the enroll scope; \
     machine, dispatcher, worker and plugin keys cannot enroll";

/// The grant an enroll writes, from the enroller as it stands now: its
/// credential and owner are locked until `tx` ends.
pub(crate) async fn enrollment_grant(
    tx: &mut sqlx::PgConnection,
    enroller: &Enroller<'_>,
    kind: Enrollee,
) -> Result<Grant, AppError> {
    let owner = enroller.ctx.user_id;
    let caller = cctui_server_kernel::key_authority::lock_caller(
        tx,
        enroller.ctx,
        enroller.credential,
        owner,
    )
    .await?
    .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "this key is no longer valid"))?;
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, owner).await?;
    match kind {
        Enrollee::Machine => Grant::machine_enrollment(&caller, ceiling),
        Enrollee::Dispatcher => Grant::dispatcher_enrollment(&caller, &ceiling),
    }
    .ok_or_else(|| AppError::new(StatusCode::FORBIDDEN, ENROLL_REQUIRED))
}

/// Create the machine row and its key in one transaction with the grant.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "enroll_machine", user_id = %enroller.ctx.user_id),
)]
async fn enroll_machine(
    pool: &sqlx::PgPool,
    enroller: &Enroller<'_>,
    hostname: &str,
    kind: &str,
) -> Result<(Uuid, String, Option<DateTime<Utc>>), AppError> {
    let user_id = enroller.ctx.user_id;
    let mut tx = pool.begin().await?;
    let grant = enrollment_grant(&mut tx, enroller, Enrollee::Machine).await?;
    let expires_at = grant.expires_at();
    let machine_id = Uuid::new_v4();
    let token = machine_token(&mint_secret());
    let key_hash = sha256_hex(&token);
    let preview = cctui_server_kernel::auth::token_preview(&token);

    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(machine_id)
    .bind(user_id)
    .bind(hostname)
    .bind(&key_hash)
    .bind(kind)
    .bind(&preview)
    .execute(&mut *tx)
    .await?;

    cctui_server_kernel::auth::register_key(
        &mut *tx,
        cctui_server_kernel::auth::NewKey {
            user_id,
            key_hash: &key_hash,
            key_preview: Some(&preview),
            label: Some(hostname),
            kind: "machine",
            machine_id: Some(machine_id),
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        },
        grant,
    )
    .await?;
    tx.commit().await?;
    Ok((machine_id, token, expires_at))
}

/// Remove a machine using its own credential.
///
/// `POST /api/v1/deenroll` authenticates the machine by its
/// own machine key. Used by ephemeral workers (one machine per pod) to clean
/// up on graceful exit so they don't accumulate in the machines tab. Revokes
/// and soft-deletes the row in one step (the admin purge flow requires a
/// prior revoke; self-deenroll does both). Unexpected pod deaths leave a row
/// to be cleaned via the admin revoke/delete UI.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "deenroll", user_id = %ctx.user_id, machine_id = ?ctx.machine_id),
)]
pub async fn deenroll<S: DispatchCore>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let machine_id = ctx
        .machine_id
        .ok_or_else(|| AppError::new(StatusCode::FORBIDDEN, "machine token required"))?;
    let credential = credential_hash(&headers)?;

    let mut tx = state.pool().begin().await?;
    let machine = cctui_server_kernel::key_authority::lock_machine(&mut tx, machine_id).await?;
    if !machine.as_ref().is_some_and(|m| holds(m, ctx.user_id, &credential)) {
        return Err(AppError::new(
            StatusCode::UNAUTHORIZED,
            "this key no longer belongs to the machine",
        ));
    }
    let dropped = sqlx::query(
        "UPDATE machines SET revoked_at = COALESCE(revoked_at, now()), deleted_at = now() \
         WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(machine_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // Auth resolves against auth_keys first; revoke the mirror row too or the
    // key keeps authenticating.
    cctui_server_kernel::key_authority::revoke_machine_keys(&mut *tx, machine_id).await?;
    let key_ids: Vec<Uuid> =
        machine.as_ref().map(|m| m.keys.iter().map(|k| k.id).collect()).unwrap_or_default();
    let issued_workers =
        cctui_server_kernel::key_authority::issued_live_workers(&mut *tx, &key_ids).await?;
    tx.commit().await?;

    if dropped > 0 {
        cctui_server_kernel::events::record(
            state.pool(),
            state.bus(),
            cctui_server_kernel::events::Event::new(
                cctui_server_kernel::events::kind::MACHINE_DELETED,
                cctui_server_kernel::events::Actor::Daemon,
            )
            .machine(machine_id)
            .user(ctx.user_id)
            .detail(serde_json::json!({ "reason": "deenrolled" })),
        );
    }
    if issued_workers {
        state.auth_config().purge_all();
    } else if let Some(machine) = machine {
        state.auth_config().purge(&machine.key_hash);
        for key in &machine.keys {
            state.auth_config().purge(&key.key_hash);
        }
    }

    tracing::info!(machine_id = %machine_id, "machine deenrolled (self)");
    Ok(StatusCode::NO_CONTENT)
}

/// Whether `credential` is a live key of `machine`, owned by `owner`: one of
/// its unrevoked, unexpired keys, or the legacy hash of a machine that has none.
fn holds(
    machine: &cctui_server_kernel::key_authority::LockedMachine,
    owner: Uuid,
    credential: &str,
) -> bool {
    if machine.owner != owner || machine.deleted {
        return false;
    }
    if machine.keys.is_empty() {
        return !machine.revoked && machine.key_hash == credential;
    }
    machine.keys.iter().any(|k| k.live && k.key_hash == credential)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn enroll_fails_on_db_error_instead_of_minting_a_scopeless_key() {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let ctx = enroller(Uuid::new_v4());
        let who = Enroller { ctx: &ctx, credential: "unused" };
        let err = enroll_machine(&pool, &who, "host", "persistent").await.unwrap_err();
        let status = axum::response::IntoResponse::into_response(err).status();
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    fn enroller(user_id: Uuid) -> AuthContext {
        AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: Scope::all().into_iter().collect(),
            expires_at: None,
        }
    }

    async fn seed_admin_user(pool: &sqlx::PgPool) -> Uuid {
        let user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user_id)
            .bind(format!("machine-scope-test-{user_id}"))
            .bind(format!("not-a-sha-{user_id}"))
            .execute(pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, user_id, &Scope::all())
            .await
            .unwrap();
        user_id
    }

    async fn insert_machine(pool: &sqlx::PgPool, user_id: Uuid, hash: &str) -> Uuid {
        let machine_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
             VALUES ($1, $2, $3, $4, 'persistent', 'prev')",
        )
        .bind(machine_id)
        .bind(user_id)
        .bind(format!("host-{machine_id}"))
        .bind(hash)
        .execute(pool)
        .await
        .unwrap();
        machine_id
    }

    async fn scopes_of(pool: &sqlx::PgPool, token: &str) -> std::collections::BTreeSet<Scope> {
        cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone())
            .validate(token)
            .await
            .expect("the machine key authenticates")
            .scopes
    }

    #[tokio::test]
    async fn machine_key_scopes_never_include_admin_or_enroll() {
        let name = "machine_key_scopes_never_include_admin_or_enroll";
        let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let admin = seed_admin_user(&pool).await;
        let ctx = enroller(admin);
        let primary = format!("not-a-sha-{admin}");
        let who = Enroller { ctx: &ctx, credential: &primary };

        let (machine_id, token, _) =
            enroll_machine(&pool, &who, "host", "persistent").await.unwrap();
        let granted: Vec<String> = sqlx::query_scalar(
            "SELECT a.scope FROM key_acls a JOIN auth_keys k ON k.id = a.key_id \
             WHERE k.machine_id = $1",
        )
        .bind(machine_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(granted.iter().any(|s| s == "read"), "the grant keeps the owner's other scopes");
        assert!(!granted.iter().any(|s| s == "admin" || s == "enroll"), "{granted:?}");
        let scopes = scopes_of(&pool, &token).await;
        assert!(scopes.contains(&Scope::Read), "{scopes:?}");
        assert!(!scopes.contains(&Scope::Enroll) && !scopes.contains(&Scope::Admin));

        let enrolled_before = machine_token(&mint_secret());
        let hash = sha256_hex(&enrolled_before);
        let old_machine = insert_machine(&pool, admin, &hash).await;
        cctui_server_kernel::auth::register_key(
            &pool,
            cctui_server_kernel::auth::NewKey {
                user_id: admin,
                key_hash: &hash,
                key_preview: Some("prev"),
                label: Some("host"),
                kind: "machine",
                machine_id: Some(old_machine),
                dispatcher_id: None,
                session_id: None,
                passkey_id: None,
            },
            cctui_server_kernel::key_authority::Grant::fixture(Scope::all(), None),
        )
        .await
        .unwrap();
        let scopes = scopes_of(&pool, &enrolled_before).await;
        assert!(scopes.contains(&Scope::Read));
        assert!(!scopes.contains(&Scope::Admin), "an already-granted admin is not honoured");
        assert!(!scopes.contains(&Scope::Enroll), "nor an already-granted enroll");

        let legacy = machine_token(&mint_secret());
        insert_machine(&pool, admin, &sha256_hex(&legacy)).await;
        let scopes = scopes_of(&pool, &legacy).await;
        assert!(scopes.contains(&Scope::Read));
        assert!(!scopes.contains(&Scope::Admin), "a legacy machine key gets no admin either");
        assert!(!scopes.contains(&Scope::Enroll), "nor enroll");

        sqlx::query("DELETE FROM users WHERE id = $1").bind(admin).execute(&pool).await.ok();
    }
}
