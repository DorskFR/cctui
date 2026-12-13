//! Kube dispatch identity: Job registration, single-use redeem of a pod's
//! service-account token for its machine key, and the one-shot env read.

mod issuers;
mod jwt;

use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use cctui_proto::api::ApiError;
use cctui_proto::dispatch_identity::{EnvResponse, RedeemRequest, RedeemResponse, RegisterRequest};
use sqlx::PgPool;
use uuid::Uuid;

use cctui_server_kernel::accounts_types::CredentialContext;

/// How long a registration nobody holds lives.
///
/// Past it a late pod fails its redeem. A dispatcher holding a queued Job keeps
/// it this far ahead.
const REGISTRATION_TTL_DAYS: i32 = 7;
const K8S_NAME_MAX: usize = 63;

type ApiResult<T> = Result<T, (StatusCode, Json<ApiError>)>;

fn api_err(status: StatusCode, error: impl Into<String>) -> (StatusCode, Json<ApiError>) {
    (status, Json(ApiError { error: error.into() }))
}

fn db_err(e: &sqlx::Error) -> (StatusCode, Json<ApiError>) {
    tracing::error!(error = %e, "dispatch identity store failed");
    api_err(StatusCode::INTERNAL_SERVER_ERROR, "dispatch identity store unavailable")
}

static ISSUERS: LazyLock<Result<issuers::Issuers, String>> = LazyLock::new(|| {
    let parsed = issuers::Issuers::from_env();
    if let Err(e) = &parsed {
        tracing::error!(error = %e, "dispatch redeem is disabled until the issuer config is fixed");
    }
    parsed
});

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|t| !t.is_empty())
}

fn is_k8s_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= K8S_NAME_MAX
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

fn is_env_name(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn check_register(req: &RegisterRequest) -> Result<(), String> {
    if !is_k8s_name(&req.namespace) {
        return Err(format!("namespace `{}` is not a Kubernetes name", req.namespace));
    }
    if !is_k8s_name(&req.job_name) {
        return Err(format!("job_name `{}` is not a Kubernetes name", req.job_name));
    }
    if req.session_id.trim().is_empty() || req.machine_key.is_empty() {
        return Err("session_id and machine_key are required".to_owned());
    }
    if let Some(bad) = req.env.keys().find(|k| !is_env_name(k)) {
        return Err(format!("env name `{bad}` is not a valid variable name"));
    }
    Ok(())
}

async fn dispatcher_of(pool: &PgPool, key: &str) -> Result<Option<(Uuid, Uuid)>, sqlx::Error> {
    crate::targets::dispatcher::live_dispatcher(pool, key).await
}

struct Registration<'a> {
    req: &'a RegisterRequest,
    dispatcher_id: Uuid,
    user_id: Uuid,
    encrypted_machine_key: String,
    encrypted_env: String,
}

/// `false` when the dispatch id is already registered.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "insert", dispatcher_id = %r.dispatcher_id, user_id = %r.user_id),
)]
async fn insert(pool: &PgPool, r: &Registration<'_>) -> Result<bool, sqlx::Error> {
    sqlx::query("DELETE FROM dispatch_identities WHERE expires_at < now()").execute(pool).await?;
    let done = sqlx::query(
        "INSERT INTO dispatch_identities \
         (dispatch_id, dispatcher_id, user_id, session_id, namespace, job_name, \
          machine_key_hash, encrypted_machine_key, encrypted_env, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now() + make_interval(days => $10)) \
         ON CONFLICT (dispatch_id) DO NOTHING",
    )
    .bind(r.req.dispatch_id)
    .bind(r.dispatcher_id)
    .bind(r.user_id)
    .bind(&r.req.session_id)
    .bind(&r.req.namespace)
    .bind(&r.req.job_name)
    .bind(cctui_server_kernel::auth::sha256_hex(&r.req.machine_key))
    .bind(&r.encrypted_machine_key)
    .bind(&r.encrypted_env)
    .bind(REGISTRATION_TTL_DAYS)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Keep a queued registration and its sealed worker key alive.
///
/// Only a live, unredeemed registration of `dispatcher_id` is held, for
/// [`REGISTRATION_TTL_DAYS`] ahead; its key is held no longer than the
/// dispatcher's own key or the key that minted it. The key's own lifetime is
/// kept aside so redeem can re-arm it from the pod's start. `false` when nothing
/// was held.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(
        code.function.name = "hold_queued",
        dispatch_id = %dispatch_id,
        dispatcher_id = %dispatcher_id,
    ),
)]
async fn hold_queued(
    pool: &PgPool,
    dispatch_id: Uuid,
    dispatcher_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let held: Vec<(String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "WITH reg AS ( \
             SELECT d.dispatch_id, COALESCE(d.key_lifetime, ( \
                 SELECT k.expires_at - k.created_at FROM auth_keys k \
                 WHERE k.key_hash = d.machine_key_hash AND k.kind = 'ephemeral')) AS lifetime \
             FROM dispatch_identities d \
             WHERE d.dispatch_id = $1 AND d.dispatcher_id = $2 \
             AND d.redeemed_at IS NULL AND d.expires_at > now() \
         ) \
         UPDATE dispatch_identities d SET held_at = now(), key_lifetime = reg.lifetime, \
         expires_at = GREATEST(d.expires_at, now() + make_interval(days => $3)) \
         FROM reg WHERE d.dispatch_id = reg.dispatch_id \
         AND d.redeemed_at IS NULL AND d.expires_at > now() \
         RETURNING d.machine_key_hash, LEAST(d.expires_at, ( \
             SELECT k.expires_at FROM dispatchers r JOIN auth_keys k ON k.key_hash = r.key_hash \
             WHERE r.id = d.dispatcher_id), ( \
             SELECT i.expires_at FROM auth_keys w JOIN auth_keys i ON i.id = w.issuer_key_id \
             WHERE w.key_hash = d.machine_key_hash))",
    )
    .bind(dispatch_id)
    .bind(dispatcher_id)
    .bind(REGISTRATION_TTL_DAYS)
    .fetch_all(&mut *tx)
    .await?;
    for (key_hash, until) in &held {
        cctui_server_kernel::key_authority::extend_ephemeral_key(&mut *tx, key_hash, *until)
            .await?;
    }
    tx.commit().await?;
    Ok(!held.is_empty())
}

/// Give a held registration's key back its own lifetime, counted from redeem.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "rearm_held_key", dispatch_id = %dispatch_id),
)]
async fn rearm_held_key(pool: &PgPool, dispatch_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let held: Option<(String, f64)> = sqlx::query_as(
        "SELECT d.machine_key_hash, EXTRACT(EPOCH FROM LEAST(d.key_lifetime, ( \
             SELECT k.expires_at - now() FROM dispatchers r \
             JOIN auth_keys k ON k.key_hash = r.key_hash WHERE r.id = d.dispatcher_id), ( \
             SELECT i.expires_at - now() FROM auth_keys w \
             JOIN auth_keys i ON i.id = w.issuer_key_id \
             WHERE w.key_hash = d.machine_key_hash)))::float8 \
         FROM dispatch_identities d \
         WHERE d.dispatch_id = $1 AND d.held_at IS NOT NULL AND d.key_lifetime IS NOT NULL",
    )
    .bind(dispatch_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((key_hash, lifetime_secs)) = held {
        cctui_server_kernel::key_authority::rearm_ephemeral_key(&mut *tx, &key_hash, lifetime_secs)
            .await?;
    }
    tx.commit().await
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    namespace: String,
    job_name: String,
    session_id: String,
    redeemed: bool,
    expired: bool,
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "binding", dispatch_id = %dispatch_id),
)]
async fn binding(pool: &PgPool, dispatch_id: Uuid) -> Result<Option<Binding>, sqlx::Error> {
    let row: Option<(String, String, String, bool, bool)> = sqlx::query_as(
        "SELECT namespace, job_name, session_id, redeemed_at IS NOT NULL, expires_at <= now() \
         FROM dispatch_identities WHERE dispatch_id = $1",
    )
    .bind(dispatch_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(namespace, job_name, session_id, redeemed, expired)| Binding {
        namespace,
        job_name,
        session_id,
        redeemed,
        expired,
    }))
}

/// Single use: the first redeem takes the encrypted key and clears it; any
/// later one finds nothing.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "claim", dispatch_id = %dispatch_id),
)]
async fn claim(
    pool: &PgPool,
    dispatch_id: Uuid,
    pod: &jwt::PodIdentity,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE dispatch_identities d SET redeemed_at = now(), issuer = $2, pod_name = $3, \
         pod_uid = $4, encrypted_machine_key = NULL \
         FROM (SELECT dispatch_id, encrypted_machine_key FROM dispatch_identities \
               WHERE dispatch_id = $1 FOR UPDATE) old \
         WHERE d.dispatch_id = old.dispatch_id AND d.redeemed_at IS NULL \
         AND d.expires_at > now() AND old.encrypted_machine_key IS NOT NULL \
         RETURNING old.encrypted_machine_key",
    )
    .bind(dispatch_id)
    .bind(&pod.issuer)
    .bind(&pod.pod_name)
    .bind(&pod.pod_uid)
    .fetch_optional(pool)
    .await
}

/// Single read, by the holder of the redeemed key only, while that key
/// still authenticates.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "take_env", dispatch_id = %dispatch_id),
)]
async fn take_env(
    pool: &PgPool,
    dispatch_id: Uuid,
    machine_key: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "UPDATE dispatch_identities d SET env_read_at = now(), encrypted_env = NULL \
         FROM (SELECT dispatch_id, encrypted_env FROM dispatch_identities \
               WHERE dispatch_id = $1 FOR UPDATE) old \
         WHERE d.dispatch_id = old.dispatch_id AND d.machine_key_hash = $2 \
         AND d.redeemed_at IS NOT NULL AND d.env_read_at IS NULL \
         AND old.encrypted_env IS NOT NULL \
         AND EXISTS (SELECT 1 FROM auth_keys k JOIN users u ON u.id = k.user_id \
                     WHERE k.key_hash = d.machine_key_hash AND ",
        cctui_server_kernel::live_key_sql!(),
        ") RETURNING old.encrypted_env",
    ))
    .bind(dispatch_id)
    .bind(cctui_server_kernel::auth::sha256_hex(machine_key))
    .fetch_optional(pool)
    .await
}

/// `POST /api/v1/dispatch/register`: a dispatcher records the Job it is about
/// to create, before creating it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "register"))]
pub async fn register<S: CredentialContext + Clone + Send + Sync + 'static>(
    State(state): State<S>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> ApiResult<StatusCode> {
    let key = bearer(&headers)
        .ok_or_else(|| api_err(StatusCode::UNAUTHORIZED, "dispatcher key required"))?;
    let (dispatcher_id, user_id) = dispatcher_of(state.pool(), key)
        .await
        .map_err(|e| db_err(&e))?
        .ok_or_else(|| api_err(StatusCode::UNAUTHORIZED, "invalid dispatcher key"))?;
    check_register(&req).map_err(|e| api_err(StatusCode::BAD_REQUEST, e))?;
    let vault = state.vault_key();
    let env = serde_json::to_string(&req.env)
        .map_err(|e| api_err(StatusCode::BAD_REQUEST, format!("env: {e}")))?;
    let registration = Registration {
        req: &req,
        dispatcher_id,
        user_id,
        encrypted_machine_key: cctui_crypto::encrypt(&req.machine_key, &vault),
        encrypted_env: cctui_crypto::encrypt(&env, &vault),
    };
    if !insert(state.pool(), &registration).await.map_err(|e| db_err(&e))? {
        return Err(api_err(StatusCode::CONFLICT, "dispatch is already registered"));
    }
    tracing::info!(
        dispatch = %req.dispatch_id, %dispatcher_id, namespace = %req.namespace,
        job = %req.job_name, "dispatch registered"
    );
    Ok(StatusCode::CREATED)
}

/// `POST /api/v1/dispatch/{id}/hold`: keep a queued Job's registration alive.
///
/// The dispatcher still holds this dispatch's Job in its queue, so its
/// registration must not expire yet.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "hold", dispatch_id = %id),
)]
pub async fn hold<S: CredentialContext + Clone + Send + Sync + 'static>(
    State(state): State<S>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> ApiResult<StatusCode> {
    let key = bearer(&headers)
        .ok_or_else(|| api_err(StatusCode::UNAUTHORIZED, "dispatcher key required"))?;
    let (dispatcher_id, _) = dispatcher_of(state.pool(), key)
        .await
        .map_err(|e| db_err(&e))?
        .ok_or_else(|| api_err(StatusCode::UNAUTHORIZED, "invalid dispatcher key"))?;
    if !hold_queued(state.pool(), id, dispatcher_id).await.map_err(|e| db_err(&e))? {
        return Err(api_err(StatusCode::NOT_FOUND, "no live, unredeemed registration to hold"));
    }
    tracing::debug!(dispatch = %id, %dispatcher_id, "queued dispatch registration held");
    Ok(StatusCode::NO_CONTENT)
}

fn rejected(dispatch_id: Uuid, why: &jwt::Rejection) -> (StatusCode, Json<ApiError>) {
    tracing::warn!(dispatch = %dispatch_id, reason = %why, "dispatch redeem rejected");
    let status = match why {
        jwt::Rejection::Keys { .. } => StatusCode::BAD_GATEWAY,
        jwt::Rejection::WrongNamespace { .. } | jwt::Rejection::WrongPod { .. } => {
            StatusCode::FORBIDDEN
        }
        _ => StatusCode::UNAUTHORIZED,
    };
    api_err(status, format!("dispatch identity rejected: {why}"))
}

/// `POST /api/v1/dispatch/redeem`: the guard-proxy trades its pod's projected
/// service-account token for the dispatch's machine key, once.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "redeem"))]
pub async fn redeem<S: CredentialContext + Clone + Send + Sync + 'static>(
    State(state): State<S>,
    Json(req): Json<RedeemRequest>,
) -> ApiResult<Json<RedeemResponse>> {
    let issuers = ISSUERS.as_ref().map_err(|e| {
        api_err(StatusCode::SERVICE_UNAVAILABLE, format!("dispatch redeem is misconfigured: {e}"))
    })?;
    let id = req.dispatch_id;
    let token = jwt::parse(&req.token).map_err(|e| rejected(id, &e))?;
    let jwks = issuers
        .keys(state.http_client(), token.issuer(), token.kid())
        .await
        .map_err(|e| rejected(id, &e))?;
    let pod =
        jwt::verify(token, &jwks, chrono::Utc::now().timestamp()).map_err(|e| rejected(id, &e))?;
    let found = binding(state.pool(), id).await.map_err(|e| db_err(&e))?;
    let bound = found.ok_or_else(|| api_err(StatusCode::NOT_FOUND, "unknown dispatch"))?;
    if bound.expired {
        return Err(api_err(StatusCode::GONE, "dispatch registration expired"));
    }
    jwt::check_binding(&pod, &bound.namespace, &bound.job_name).map_err(|e| rejected(id, &e))?;
    if bound.redeemed {
        return Err(api_err(StatusCode::CONFLICT, "dispatch identity was already redeemed"));
    }
    let sealed = claim(state.pool(), id, &pod)
        .await
        .map_err(|e| db_err(&e))?
        .ok_or_else(|| api_err(StatusCode::CONFLICT, "dispatch identity was already redeemed"))?;
    let machine_key = cctui_crypto::decrypt(&sealed, &state.vault_key()).ok_or_else(|| {
        api_err(StatusCode::INTERNAL_SERVER_ERROR, "stored machine key is unreadable")
    })?;
    if let Err(error) = rearm_held_key(state.pool(), id).await {
        tracing::warn!(dispatch = %id, %error, "held worker key keeps its queue expiry");
    }
    tracing::info!(
        dispatch = %id, session = %bound.session_id, pod = %pod.pod_name, issuer = %pod.issuer,
        service_account = ?pod.service_account, "dispatch identity redeemed"
    );
    Ok(Json(RedeemResponse { machine_key }))
}

/// `GET /api/v1/dispatch/{id}/env`: the payload env, once, to the redeemed key.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(code.function.name = "env", dispatch_id = %id),
)]
pub async fn env<S: CredentialContext + Clone + Send + Sync + 'static>(
    State(state): State<S>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> ApiResult<Json<EnvResponse>> {
    let key = bearer(&headers)
        .ok_or_else(|| api_err(StatusCode::UNAUTHORIZED, "machine key required"))?;
    let sealed =
        take_env(state.pool(), id, key).await.map_err(|e| db_err(&e))?.ok_or_else(|| {
            api_err(StatusCode::NOT_FOUND, "no env for this key (not redeemed, or already read)")
        })?;
    let env: BTreeMap<String, String> = cctui_crypto::decrypt(&sealed, &state.vault_key())
        .and_then(|json| serde_json::from_str(&json).ok())
        .ok_or_else(|| api_err(StatusCode::INTERNAL_SERVER_ERROR, "stored env is unreadable"))?;
    Ok(Json(EnvResponse { env }))
}

#[cfg(test)]
mod tests;
