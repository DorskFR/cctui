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
    fields(dispatcher_id = %r.dispatcher_id, user_id = %r.user_id)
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

/// The latest a registration's sealed worker key may live: no later than the
/// dispatcher's current key or the key that minted it.
struct LockedWorker {
    cap: Option<chrono::DateTime<chrono::Utc>>,
}

/// The live worker key `key_hash` names, when it was minted for `dispatcher_id`.
/// The keys capping it are share-locked, then the worker key, until `tx` ends.
async fn locked_worker(
    tx: &mut sqlx::PgConnection,
    key_hash: &str,
    dispatcher_id: Uuid,
) -> Result<Option<LockedWorker>, sqlx::Error> {
    let issuer: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT issuer_key_id FROM auth_keys \
         WHERE key_hash = $1 AND kind = 'ephemeral' AND worker_dispatcher_id = $2",
    )
    .bind(key_hash)
    .bind(dispatcher_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(issuer) = issuer else { return Ok(None) };
    let caps: Vec<Option<chrono::DateTime<chrono::Utc>>> = sqlx::query_scalar(
        "SELECT expires_at FROM auth_keys \
         WHERE id = $1 OR key_hash = (SELECT key_hash FROM dispatchers WHERE id = $2) \
         ORDER BY id FOR SHARE",
    )
    .bind(issuer)
    .bind(dispatcher_id)
    .fetch_all(&mut *tx)
    .await?;
    let live: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM auth_keys \
         WHERE key_hash = $1 AND kind = 'ephemeral' AND worker_dispatcher_id = $2 \
         AND revoked_at IS NULL AND expires_at > now() FOR UPDATE",
    )
    .bind(key_hash)
    .bind(dispatcher_id)
    .fetch_optional(&mut *tx)
    .await?;
    Ok(live.map(|_| LockedWorker { cap: caps.into_iter().flatten().min() }))
}

/// Keep a queued registration and its sealed worker key alive.
///
/// Only a live, unredeemed registration of `dispatcher_id` sealing a worker key
/// minted for that dispatcher is held, for [`REGISTRATION_TTL_DAYS`] ahead; the
/// key is held no longer than [`locked_worker`] allows. The key's own lifetime is
/// kept aside so redeem can re-arm it from the pod's start. `false` when nothing
/// was held.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(dispatch_id = %dispatch_id, dispatcher_id = %dispatcher_id)
)]
async fn hold_queued(
    pool: &PgPool,
    dispatch_id: Uuid,
    dispatcher_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let key_hash: Option<String> = sqlx::query_scalar(
        "SELECT machine_key_hash FROM dispatch_identities \
         WHERE dispatch_id = $1 AND dispatcher_id = $2 \
         AND redeemed_at IS NULL AND expires_at > now() FOR UPDATE",
    )
    .bind(dispatch_id)
    .bind(dispatcher_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(key_hash) = key_hash else { return Ok(false) };
    let Some(worker) = locked_worker(&mut tx, &key_hash, dispatcher_id).await? else {
        return Ok(false);
    };
    let until: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE dispatch_identities d SET held_at = now(), \
         key_lifetime = COALESCE(d.key_lifetime, ( \
             SELECT k.expires_at - k.created_at FROM auth_keys k \
             WHERE k.key_hash = d.machine_key_hash AND k.kind = 'ephemeral')), \
         expires_at = GREATEST(d.expires_at, now() + make_interval(days => $2)) \
         WHERE d.dispatch_id = $1 RETURNING d.expires_at",
    )
    .bind(dispatch_id)
    .bind(REGISTRATION_TTL_DAYS)
    .fetch_one(&mut *tx)
    .await?;
    let until = worker.cap.map_or(until, |cap| cap.min(until));
    cctui_server_kernel::key_authority::extend_ephemeral_key(&mut *tx, &key_hash, until).await?;
    tx.commit().await?;
    Ok(true)
}

/// Give a held registration's key back its own lifetime, counted from redeem,
/// no longer than [`locked_worker`] allows.
#[tracing::instrument(target = "otel", skip_all, fields(dispatch_id = %dispatch_id))]
async fn rearm_held_key(pool: &PgPool, dispatch_id: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let held: Option<(String, Uuid, f64)> = sqlx::query_as(
        "SELECT machine_key_hash, dispatcher_id, EXTRACT(EPOCH FROM key_lifetime)::float8 \
         FROM dispatch_identities \
         WHERE dispatch_id = $1 AND held_at IS NOT NULL AND key_lifetime IS NOT NULL",
    )
    .bind(dispatch_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((key_hash, dispatcher_id, lifetime)) = held else { return Ok(()) };
    let Some(worker) = locked_worker(&mut tx, &key_hash, dispatcher_id).await? else {
        return Ok(());
    };
    let lifetime_secs: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM LEAST(make_interval(secs => $1), $2 - now()))::float8",
    )
    .bind(lifetime)
    .bind(worker.cap)
    .fetch_one(&mut *tx)
    .await?;
    cctui_server_kernel::key_authority::rearm_ephemeral_key(&mut *tx, &key_hash, lifetime_secs)
        .await?;
    tx.commit().await
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    namespace: String,
    job_name: String,
    session_id: String,
    expired: bool,
}

#[tracing::instrument(target = "otel", skip_all, fields(dispatch_id = %dispatch_id))]
async fn binding(pool: &PgPool, dispatch_id: Uuid) -> Result<Option<Binding>, sqlx::Error> {
    let row: Option<(String, String, String, bool)> = sqlx::query_as(
        "SELECT namespace, job_name, session_id, expires_at <= now() \
         FROM dispatch_identities WHERE dispatch_id = $1",
    )
    .bind(dispatch_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(namespace, job_name, session_id, expired)| Binding {
        namespace,
        job_name,
        session_id,
        expired,
    }))
}

/// One pod's: the first redeem binds the key to its pod. The same pod may ask
/// again for two minutes, because the first answer can be lost on its way, but
/// not once its env was read; [`take_env`] clears the key, else
/// [`forget_spent_keys`].
#[tracing::instrument(target = "otel", skip_all, fields(dispatch_id = %dispatch_id))]
async fn claim(
    pool: &PgPool,
    dispatch_id: Uuid,
    pod: &jwt::PodIdentity,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE dispatch_identities d SET redeemed_at = COALESCE(d.redeemed_at, now()), \
         issuer = $2, pod_name = $3, pod_uid = $4 \
         FROM (SELECT dispatch_id, encrypted_machine_key FROM dispatch_identities \
               WHERE dispatch_id = $1 FOR UPDATE) old \
         WHERE d.dispatch_id = old.dispatch_id \
         AND (d.redeemed_at IS NULL OR (d.issuer = $2 AND d.pod_uid = $4 \
              AND d.env_read_at IS NULL AND d.redeemed_at > now() - interval '2 minutes')) \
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

/// Clears the keys no pod may ask for again: a worker that never read its env
/// leaves one behind.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn forget_spent_keys(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE dispatch_identities SET encrypted_machine_key = NULL \
         WHERE encrypted_machine_key IS NOT NULL \
         AND redeemed_at <= now() - interval '2 minutes'",
    )
    .execute(pool)
    .await
    .map(drop)
}

/// Single read, by the holder of the redeemed key only, while that key
/// still authenticates.
#[tracing::instrument(target = "otel", skip_all, fields(dispatch_id = %dispatch_id))]
async fn take_env(
    pool: &PgPool,
    dispatch_id: Uuid,
    machine_key: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "UPDATE dispatch_identities d SET env_read_at = now(), encrypted_env = NULL, \
         encrypted_machine_key = NULL \
         FROM (SELECT dispatch_id, encrypted_env FROM dispatch_identities \
               WHERE dispatch_id = $1 FOR UPDATE) old \
         WHERE d.dispatch_id = old.dispatch_id AND d.machine_key_hash = $2 \
         AND d.redeemed_at IS NOT NULL AND d.env_read_at IS NULL \
         AND old.encrypted_env IS NOT NULL \
         AND EXISTS (SELECT 1 FROM auth_keys k JOIN users u ON u.id = k.user_id \
                     WHERE k.key_hash = d.machine_key_hash AND k.kind = 'ephemeral' AND ",
        cctui_server_kernel::live_key_sql!(),
        ") RETURNING old.encrypted_env",
    ))
    .bind(dispatch_id)
    .bind(cctui_server_kernel::auth::sha256_hex(machine_key))
    .fetch_optional(pool)
    .await
}

/// Whether `key_hash` is a live worker key minted for `dispatcher_id`.
async fn minted_for(
    pool: &PgPool,
    key_hash: &str,
    dispatcher_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM auth_keys k JOIN users u ON u.id = k.user_id \
         WHERE k.key_hash = $1 AND k.kind = 'ephemeral' AND k.worker_dispatcher_id = $2 AND ",
        cctui_server_kernel::live_key_sql!(),
        ")"
    ))
    .bind(key_hash)
    .bind(dispatcher_id)
    .fetch_one(pool)
    .await
}

/// `POST /api/v1/dispatch/register`: a dispatcher records the Job it is about
/// to create, before creating it.
#[tracing::instrument(target = "otel", skip_all)]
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
    let key_hash = cctui_server_kernel::auth::sha256_hex(&req.machine_key);
    if !minted_for(state.pool(), &key_hash, dispatcher_id).await.map_err(|e| db_err(&e))? {
        return Err(api_err(
            StatusCode::FORBIDDEN,
            "machine_key is not a live worker key dispatched through this dispatcher",
        ));
    }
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
#[tracing::instrument(target = "otel", skip_all, fields(dispatch_id = %id))]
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
#[tracing::instrument(target = "otel", skip_all)]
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
#[tracing::instrument(target = "otel", skip_all, fields(dispatch_id = %id))]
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
