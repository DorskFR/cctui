//! Device-authorization login.
//!
//! A headless client (`cctui login` over SSH) asks for a code, prints it, and
//! polls. A signed-in browser user approves that code, and the next poll mints
//! the key — once. `start` and `poll` are unauthenticated by necessity: the
//! device has no credential yet, which is the entire point. What protects them
//! is that a request is worthless until a real user approves it, the device
//! code is a 256-bit secret stored only as a hash, codes expire in
//! [`TTL_MINUTES`], and polling faster than [`INTERVAL_SECS`] is refused.

use std::collections::BTreeSet;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;

pub use cctui_proto::api::device_auth::{
    DeviceAuthDecision, DeviceAuthPoll, DeviceAuthPollRequest, DeviceAuthRequestInfo,
    DeviceAuthStart, DeviceAuthStartRequest, DeviceAuthStatus,
};

use cctui_server_kernel::auth::{self, AuthContext, Scope};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::key_authority::{DEVICE_LOGIN_KIND, LockedCaller};

pub const TTL_MINUTES: i64 = 10;
pub const INTERVAL_SECS: i64 = 5;
/// Polls closer together than this are refused. Below `INTERVAL_SECS` so a
/// client that honours the advertised interval never trips it on jitter.
const MIN_POLL_GAP_SECS: i64 = 2;

/// A device key is a sign-in: it lasts this long from its approval.
pub const DEVICE_KEY_DAYS: i64 = 30;

/// `start` is unauthenticated, so the only thing bounding it is this: per
/// client address per minute, and a ceiling on how many requests may be alive
/// at once across the deployment.
///
/// Per caller address per minute, and **per replica**: the limiter is an
/// in-process map, so a deployment running `n` replicas behind a load balancer
/// admits up to `n ×` these numbers before refusing. With the 2 replicas this
/// runs, the effective ceiling is 20 starts and 120 polls a minute per caller.
/// That is deliberate — the figures are sized so the per-replica multiple is
/// still far below what hurts, and the durable bound on abuse is the per-caller
/// pending cap below, which is counted in the database and so is cluster-wide.
pub const START_PER_MIN: usize = 10;
pub const POLL_PER_MIN: usize = 60;
/// Live requests one caller may have waiting. A human runs one `cctui login` at
/// a time; this is per caller so a flood cannot deny anyone else a login.
pub const MAX_PENDING_PER_CALLER: i64 = 10;
/// Last-resort bound on the table as a whole.
///
/// Far above anything legitimate
/// traffic reaches, because hitting it *does* refuse honest logins: it exists
/// only so the row count and the `user_code` space cannot grow without limit.
pub const MAX_PENDING_TOTAL: i64 = 20_000;

/// Refusing on the global ceiling denies honest logins, so it must stay far out
/// of reach of any realistic number of callers; the per-caller cap is what does
/// the work.
const _: () = assert!(MAX_PENDING_TOTAL > MAX_PENDING_PER_CALLER * 100);

/// No vowels (so no code spells a word), and no glyph pair a terminal font
/// renders alike: the user is reading this off one screen and typing it into
/// another.
const CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ23456789";

#[derive(sqlx::FromRow)]
struct RequestRow {
    id: Uuid,
    user_code: String,
    client_name: Option<String>,
    client_ip: Option<String>,
    user_agent: Option<String>,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_polled_at: Option<DateTime<Utc>>,
    approved_at: Option<DateTime<Utc>>,
    approved_by: Option<Uuid>,
    approver_key_id: Option<Uuid>,
    approved_scopes: Option<Vec<String>>,
    denied_at: Option<DateTime<Utc>>,
    claimed_at: Option<DateTime<Utc>>,
}

impl RequestRow {
    fn status(&self, now: DateTime<Utc>) -> DeviceAuthStatus {
        if self.denied_at.is_some() {
            DeviceAuthStatus::Denied
        } else if self.expires_at <= now || self.claimed_at.is_some() {
            DeviceAuthStatus::Expired
        } else if self.approved_at.is_some() {
            DeviceAuthStatus::Approved
        } else {
            DeviceAuthStatus::Pending
        }
    }

    fn expires_in_secs(&self, now: DateTime<Utc>) -> u32 {
        u32::try_from((self.expires_at - now).num_seconds().max(0)).unwrap_or(0)
    }
}

const SELECT_BY_DEVICE_CODE: &str = "SELECT id, user_code, client_name, client_ip, user_agent, \
     created_at, expires_at, last_polled_at, approved_at, approved_by, \
     approver_key_id, approved_scopes, denied_at, claimed_at \
     FROM device_auth_requests WHERE device_code_hash = $1";

const SELECT_BY_USER_CODE: &str = "SELECT id, user_code, client_name, client_ip, user_agent, \
     created_at, expires_at, last_polled_at, approved_at, approved_by, \
     approver_key_id, approved_scopes, denied_at, claimed_at \
     FROM device_auth_requests WHERE user_code = $1";

#[must_use]
pub fn generate_user_code() -> String {
    let raw = *Uuid::new_v4().as_bytes();
    let picked: String = raw
        .iter()
        .take(8)
        .map(|b| char::from(CODE_ALPHABET[usize::from(*b) % CODE_ALPHABET.len()]))
        .collect();
    format!("{}-{}", &picked[..4], &picked[4..])
}

/// Accept what the user typed: case and the separator are cosmetic.
#[must_use]
pub fn normalize_user_code(raw: &str) -> String {
    let stripped: String =
        raw.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect();
    if stripped.len() == 8 { format!("{}-{}", &stripped[..4], &stripped[4..]) } else { stripped }
}

pub use cctui_server_kernel::client_addr::{PeerAddr, caller_key};

fn throttle(bucket: &str, caller: &str, max: usize) -> Result<(), AppError> {
    let key = format!("device-{bucket}:{caller}");
    if cctui_server_kernel::peer_limits::limiter().admit(&key, max, std::time::Instant::now()) {
        return Ok(());
    }
    Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "too many device-login requests, slow down"))
}

/// `POST /api/v1/auth/device/start` — unauthenticated.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "start"))]
pub async fn start<S: KernelContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    headers: axum::http::HeaderMap,
    Json(req): Json<DeviceAuthStartRequest>,
) -> Result<Json<DeviceAuthStart>, AppError> {
    let caller = caller_key(&headers, peer, state.config().trusted_proxy_hops);
    throttle("start", &caller, START_PER_MIN)?;
    reap_expired(state.pool()).await;

    if pending_for_caller(state.pool(), &caller).await? >= MAX_PENDING_PER_CALLER {
        return Err(AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too many device logins already pending for this caller",
        ));
    }
    if pending_total(state.pool()).await? >= MAX_PENDING_TOTAL {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many device logins are pending, try again shortly",
        ));
    }

    let device_code = auth::mint_secret();
    let hash = auth::sha256_hex(&device_code);
    let expires_at = Utc::now() + Duration::minutes(TTL_MINUTES);
    let client_name = req.client_name.as_deref().map(|n| n.chars().take(80).collect::<String>());
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(200).collect::<String>());

    let mut user_code = String::new();
    // A user code is only 8 symbols; a collision with a live request is rare but
    // must not be fatal.
    for attempt in 0..5 {
        let candidate = generate_user_code();
        let inserted = sqlx::query(
            "INSERT INTO device_auth_requests (device_code_hash, user_code, client_name, \
             expires_at, client_ip, user_agent) VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (user_code) DO NOTHING",
        )
        .bind(&hash)
        .bind(&candidate)
        .bind(client_name.as_deref())
        .bind(expires_at)
        .bind(&caller)
        .bind(user_agent.as_deref())
        .execute(state.pool())
        .await?
        .rows_affected();
        if inserted == 1 {
            user_code = candidate;
            break;
        }
        tracing::warn!(attempt, "device auth: user code collision");
    }
    if user_code.is_empty() {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not allocate a device code, try again",
        ));
    }

    let base = state.config().external_url.trim_end_matches('/');
    let verification_uri = format!("{base}/device");
    let verification_uri_complete = format!("{verification_uri}?code={user_code}");
    Ok(Json(DeviceAuthStart {
        device_code,
        user_code,
        verification_uri,
        verification_uri_complete,
        expires_in_secs: u32::try_from(TTL_MINUTES * 60).unwrap_or(600),
        interval_secs: u32::try_from(INTERVAL_SECS).unwrap_or(5),
    }))
}

/// Live requests this caller is already holding. Counted per caller so one
/// flood cannot spend the allowance every other user needs to log in.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "pending_for_caller"))]
async fn pending_for_caller(pool: &PgPool, caller: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM device_auth_requests \
         WHERE expires_at > now() AND claimed_at IS NULL AND denied_at IS NULL \
         AND client_ip IS NOT DISTINCT FROM $1",
    )
    .bind(caller)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "pending_total"))]
async fn pending_total(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM device_auth_requests \
         WHERE expires_at > now() AND claimed_at IS NULL AND denied_at IS NULL",
    )
    .fetch_one(pool)
    .await
}

/// `POST /api/v1/auth/device/poll` — unauthenticated.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "poll"))]
pub async fn poll<S: KernelContext>(
    State(state): State<S>,
    PeerAddr(peer): PeerAddr,
    headers: axum::http::HeaderMap,
    Json(req): Json<DeviceAuthPollRequest>,
) -> Result<Json<DeviceAuthPoll>, AppError> {
    let caller = caller_key(&headers, peer, state.config().trusted_proxy_hops);
    throttle("poll", &caller, POLL_PER_MIN)?;
    let hash = auth::sha256_hex(&req.device_code);
    let row = sqlx::query_as::<_, RequestRow>(SELECT_BY_DEVICE_CODE)
        .bind(&hash)
        .fetch_optional(state.pool())
        .await?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "unknown device code"))?;

    let now = Utc::now();
    if row.last_polled_at.is_some_and(|at| now - at < Duration::seconds(MIN_POLL_GAP_SECS)) {
        return Err(AppError::new(StatusCode::TOO_MANY_REQUESTS, "slow down"));
    }
    let _ = sqlx::query("UPDATE device_auth_requests SET last_polled_at = now() WHERE id = $1")
        .bind(row.id)
        .execute(state.pool())
        .await?;

    let status = row.status(now);
    if status != DeviceAuthStatus::Approved {
        return Ok(Json(DeviceAuthPoll { status, token: None }));
    }

    let (Some(user_id), Some(approved_at)) = (row.approved_by, row.approved_at) else {
        return Ok(Json(DeviceAuthPoll { status: DeviceAuthStatus::Expired, token: None }));
    };

    // One transaction: a mint that fails must not leave the request claimed,
    // or the approval is spent with no key issued and the user must start over.
    let mut tx = state.pool().begin().await?;
    if !lock_owner(&mut tx, user_id).await? || !claim(&mut *tx, row.id).await? {
        return Ok(Json(DeviceAuthPoll { status: DeviceAuthStatus::Expired, token: None }));
    }
    let Some(approver) = approved_authority(&mut tx, user_id, &row).await? else {
        sqlx::query("UPDATE device_auth_requests SET expires_at = now() WHERE id = $1")
            .bind(row.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(%user_id, user_code = %row.user_code, "device auth refused: approver lapsed");
        return Ok(Json(DeviceAuthPoll { status: DeviceAuthStatus::Expired, token: None }));
    };
    let expires_at = approved_at + Duration::days(DEVICE_KEY_DAYS);
    let token =
        mint_device_token(&mut tx, user_id, &approver, row.client_name.as_deref(), expires_at)
            .await?;
    tx.commit().await?;
    tracing::info!(%user_id, user_code = %row.user_code, "device auth claimed");
    Ok(Json(DeviceAuthPoll { status: DeviceAuthStatus::Approved, token: Some(token) }))
}

/// What the approver authorized, narrowed to what its key holds now; `None`
/// once that key was revoked or expired, its owner disabled, or no approver was
/// recorded.
///
/// The owner's row, then the approver's key, stay share-locked until the
/// issuing transaction ends: the `users` → `auth_keys` order every key lock takes,
/// so a revocation or scope edit lands either before this check or after the
/// device key exists.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "approved_authority", request_id = %row.id))]
async fn approved_authority(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    row: &RequestRow,
) -> Result<Option<LockedCaller>, sqlx::Error> {
    let (Some(key_id), Some(scopes)) = (row.approver_key_id, row.approved_scopes.as_ref()) else {
        return Ok(None);
    };
    let authorized: BTreeSet<Scope> = scopes.iter().filter_map(|s| Scope::parse(s)).collect();
    cctui_server_kernel::key_authority::lock_approver(conn, user_id, key_id, &authorized).await
}

/// Taken before the request row: a user purge locks `users`, then cascades into
/// `device_auth_requests`. `false` once the owner is gone.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "lock_owner", user_id = %user_id))]
async fn lock_owner(conn: &mut sqlx::PgConnection, user_id: Uuid) -> Result<bool, sqlx::Error> {
    let owner: Option<Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE id = $1 FOR SHARE")
        .bind(user_id)
        .fetch_optional(conn)
        .await?;
    Ok(owner.is_some())
}

/// The one-time claim: the conditional UPDATE is the whole guard, so two polls
/// racing cannot both mint. `true` when this caller won it.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "claim", request_id = %id))]
async fn claim(exec: impl sqlx::PgExecutor<'_>, id: Uuid) -> Result<bool, sqlx::Error> {
    let claimed: Option<(Uuid,)> = sqlx::query_as(
        "UPDATE device_auth_requests SET claimed_at = now() \
         WHERE id = $1 AND claimed_at IS NULL AND approved_at IS NOT NULL AND expires_at > now() \
         RETURNING id",
    )
    .bind(id)
    .fetch_optional(exec)
    .await?;
    Ok(claimed.is_some())
}

/// Record the browser user's decision. Rows affected is 0 when the code is
/// unknown, expired or already decided.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "set_decision", user_id = %approver.user_id, approve))]
async fn set_decision(
    pool: &PgPool,
    code: &str,
    approver: &AuthContext,
    approve: bool,
) -> Result<u64, sqlx::Error> {
    let result = if approve {
        let scopes: Vec<&str> = approver.scopes.iter().map(|s| s.as_str()).collect();
        sqlx::query(
            "UPDATE device_auth_requests \
             SET approved_at = now(), approved_by = $2, approver_key_id = $3, \
             approved_scopes = $4 \
             WHERE user_code = $1 AND approved_at IS NULL AND denied_at IS NULL \
             AND claimed_at IS NULL AND expires_at > now()",
        )
        .bind(code)
        .bind(approver.user_id)
        .bind(approver.key_id)
        .bind(scopes)
        .execute(pool)
        .await?
    } else {
        sqlx::query(
            "UPDATE device_auth_requests SET denied_at = now() \
             WHERE user_code = $1 AND approved_at IS NULL AND denied_at IS NULL \
             AND expires_at > now()",
        )
        .bind(code)
        .execute(pool)
        .await?
    };
    Ok(result.rows_affected())
}

/// The same credential shape `POST /users/{id}/tokens` mints, holding what
/// the approver authorized within the current ceiling.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "mint_device_token", user_id = %user_id))]
async fn mint_device_token(
    conn: &mut sqlx::PgConnection,
    user_id: Uuid,
    approver: &LockedCaller,
    client_name: Option<&str>,
    expires_at: DateTime<Utc>,
) -> Result<String, AppError> {
    let token = auth::user_token(&auth::mint_secret());
    let hash = auth::sha256_hex(&token);
    let preview = auth::token_preview(&token);
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *conn, user_id).await?;
    let label = format!("device: {}", client_name.unwrap_or("cctui"));
    let grant =
        cctui_server_kernel::key_authority::Grant::device_login(approver, &ceiling, expires_at);
    let key = auth::NewKey {
        user_id,
        key_hash: &hash,
        key_preview: Some(&preview),
        label: Some(&label),
        kind: DEVICE_LOGIN_KIND,
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    cctui_server_kernel::key_authority::mirror_user_token(&mut *conn, &key, &grant).await?;
    auth::register_key(&mut *conn, key, grant).await?;
    Ok(token)
}

/// `GET /api/v1/auth/device/{user_code}` — what the approval page shows.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "info"))]
pub async fn info<S: KernelContext>(
    State(state): State<S>,
    Path(user_code): Path<String>,
) -> Result<Json<DeviceAuthRequestInfo>, AppError> {
    let code = normalize_user_code(&user_code);
    let row = sqlx::query_as::<_, RequestRow>(SELECT_BY_USER_CODE)
        .bind(&code)
        .fetch_optional(state.pool())
        .await?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "unknown code"))?;
    let now = Utc::now();
    Ok(Json(DeviceAuthRequestInfo {
        user_code: row.user_code.clone(),
        client_name: row.client_name.clone(),
        expires_in_secs: row.expires_in_secs(now),
        status: row.status(now),
        client_ip: row.client_ip.clone(),
        user_agent: row.user_agent.clone(),
        created_at: row.created_at,
    }))
}

/// `POST /api/v1/auth/device/{user_code}/decision` — approve or deny, as the
/// signed-in user whose key the device will receive.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "decide", user_id = %ctx.user_id))]
pub async fn decide<S: KernelContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(user_code): Path<String>,
    Json(req): Json<DeviceAuthDecision>,
) -> Result<StatusCode, AppError> {
    may_approve(state.pool(), &ctx).await?;
    let code = normalize_user_code(&user_code);
    if set_decision(state.pool(), &code, &ctx, req.approve).await? == 0 {
        return Err(AppError::new(StatusCode::CONFLICT, "code is unknown, expired or decided"));
    }
    tracing::info!(user_id = %ctx.user_id, %code, approve = req.approve, "device auth decided");
    Ok(StatusCode::NO_CONTENT)
}

/// Only a person's key may approve: no machine, dispatcher, worker or plugin
/// key, and no legacy credential without an `auth_keys` row, whose revocation
/// the claim could not see. The device receives what the approver holds.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "may_approve", user_id = %ctx.user_id))]
async fn may_approve(pool: &PgPool, ctx: &AuthContext) -> Result<(), AppError> {
    if !auth::is_human_credential(pool, ctx).await? {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "only a user credential can approve a device login",
        ));
    }
    let registered: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_keys WHERE id = $1 AND user_id = $2)",
    )
    .bind(ctx.key_id)
    .bind(ctx.user_id)
    .fetch_one(pool)
    .await?;
    if !registered {
        return Err(AppError::new(
            StatusCode::FORBIDDEN,
            "this credential predates managed keys: sign in again to approve a device",
        ));
    }
    Ok(())
}

/// An expired request is already unusable, so it is dropped as soon as the
/// grace period that keeps a racing poll's `Expired` answer honest has passed.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "reap_expired"))]
async fn reap_expired(pool: &PgPool) {
    let _ = sqlx::query(
        "DELETE FROM device_auth_requests WHERE expires_at < now() - interval '5 minutes'",
    )
    .execute(pool)
    .await;
}

#[cfg(test)]
mod tests {
    use super::{
        AuthContext, CODE_ALPHABET, DeviceAuthStatus, RequestRow, Utc, generate_user_code,
        normalize_user_code,
    };
    use axum::http::StatusCode;
    use chrono::Duration;
    use uuid::Uuid;

    fn row() -> RequestRow {
        RequestRow {
            id: Uuid::new_v4(),
            user_code: "BCDF-2345".to_owned(),
            client_name: None,
            client_ip: None,
            user_agent: None,
            created_at: Utc::now(),
            expires_at: Utc::now() + Duration::minutes(5),
            last_polled_at: None,
            approved_at: None,
            approved_by: None,
            approver_key_id: None,
            approved_scopes: None,
            denied_at: None,
            claimed_at: None,
        }
    }

    #[test]
    fn a_user_code_is_readable_off_a_screen() {
        let code = generate_user_code();
        assert_eq!(code.len(), 9);
        assert_eq!(&code[4..5], "-");
        assert!(
            code.bytes().filter(|b| *b != b'-').all(|b| CODE_ALPHABET.contains(&b)),
            "{code} left the alphabet"
        );
    }

    #[test]
    fn typing_is_forgiven_but_a_wrong_length_is_not_reformatted() {
        assert_eq!(normalize_user_code("bcdf 2345"), "BCDF-2345");
        assert_eq!(normalize_user_code("BCDF-2345"), "BCDF-2345");
        assert_eq!(normalize_user_code("bcdf23"), "BCDF23");
    }

    /// `start` is unauthenticated, so without a per-caller bound anyone who can
    /// reach the server can fill the table and exhaust the `user_code` space.
    #[test]
    fn start_is_bounded_per_caller_address() {
        // The limiter is a process-wide static shared with every other test, so
        // this bucket has to be unique or a collision eats the allowance.
        let ip = format!("throttle-{}", Uuid::new_v4());
        for i in 0..super::START_PER_MIN {
            assert!(
                super::throttle("start", &ip, super::START_PER_MIN).is_ok(),
                "call {i} is within the window"
            );
        }
        let refused =
            super::throttle("start", &ip, super::START_PER_MIN).expect_err("the next is refused");
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);

        let other = format!("throttle-{}", Uuid::new_v4());
        assert!(super::throttle("start", &other, super::START_PER_MIN).is_ok());
        // And polling is counted separately from starting.
        assert!(super::throttle("poll", &ip, super::POLL_PER_MIN).is_ok());
    }

    /// R5: the map must not keep a key per attacker-chosen address forever.
    #[test]
    fn idle_limiter_keys_are_swept_so_a_flood_does_not_leak_memory() {
        use cctui_server_kernel::peer_limits::Limiter;
        let limiter = Limiter::default();
        let now = std::time::Instant::now();

        for i in 0..50 {
            assert!(limiter.admit(&format!("device-start:10.0.0.{i}"), 10, now));
        }
        assert_eq!(limiter.len(), 50, "one window per caller while they are live");

        // A sweep inside the window keeps them: they still carry a count.
        limiter.sweep(now + std::time::Duration::from_secs(1));
        assert_eq!(limiter.len(), 50);

        // Once every window has elapsed the keys carry nothing and must go.
        limiter.sweep(now + std::time::Duration::from_mins(2));
        assert_eq!(limiter.len(), 0, "elapsed windows are dropped");

        // And admitting again after the window does not accumulate.
        let later = now + std::time::Duration::from_mins(4);
        assert!(limiter.admit("device-start:10.0.0.1", 10, later));
        assert_eq!(limiter.len(), 1);
    }

    /// R4's lockout half: the cap must bound the flooder, not the deployment.
    #[tokio::test]
    async fn the_pending_cap_counts_per_caller_not_globally() {
        let name = "the_pending_cap_counts_per_caller_not_globally";
        let Some(pool) = test_pool(name).await else { return };
        // Unique per run: other tests insert rows for literal addresses, and a
        // collision would make the isolation assertion below flaky.
        let flooder = format!("flooder-{}", Uuid::new_v4());
        let honest = format!("honest-{}", Uuid::new_v4());

        for _ in 0..super::MAX_PENDING_PER_CALLER {
            insert_pending(&pool, &flooder).await;
        }
        assert_eq!(
            super::pending_for_caller(&pool, &flooder).await.unwrap(),
            super::MAX_PENDING_PER_CALLER,
            "the flooder has spent its own allowance"
        );
        assert_eq!(
            super::pending_for_caller(&pool, &honest).await.unwrap(),
            0,
            "and none of anyone else's: an honest login is still allowed"
        );
        // The global count is shared with every other test on this database, so
        // only its relation to the per-caller cap is asserted here.
        assert!(
            super::pending_total(&pool).await.unwrap() >= super::MAX_PENDING_PER_CALLER,
            "the flooder's rows are counted in the global total too"
        );

        sqlx::query("DELETE FROM device_auth_requests WHERE client_ip = $1")
            .bind(&flooder)
            .execute(&pool)
            .await
            .unwrap();
    }

    async fn insert_pending(pool: &sqlx::PgPool, caller: &str) {
        sqlx::query(
            "INSERT INTO device_auth_requests (device_code_hash, user_code, expires_at, client_ip) \
             VALUES ($1, $2, now() + interval '10 minutes', $3)",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(super::generate_user_code())
        .bind(caller)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn seed(pool: &sqlx::PgPool, code: &str, ttl: Duration) -> (Uuid, Uuid) {
        let user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(user_id)
            .bind(format!("device-auth-{user_id}"))
            .bind(format!("h-{user_id}"))
            .execute(pool)
            .await
            .unwrap();
        for scope in ["read", "dispatch"] {
            sqlx::query("INSERT INTO user_acls (user_id, scope) VALUES ($1, $2)")
                .bind(user_id)
                .bind(scope)
                .execute(pool)
                .await
                .unwrap();
        }
        let id: (Uuid,) = sqlx::query_as(
            "INSERT INTO device_auth_requests (device_code_hash, user_code, client_name, \
             expires_at) VALUES ($1, $2, 'cctui test', now() + $3::interval) RETURNING id",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(code)
        .bind(format!("{} seconds", ttl.num_seconds()))
        .fetch_one(pool)
        .await
        .unwrap();
        (id.0, user_id)
    }

    async fn test_pool(name: &str) -> Option<sqlx::PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    async fn key(pool: &sqlx::PgPool, user_id: Uuid, kind: &str, scopes: &[&str]) -> AuthContext {
        use cctui_server_kernel::auth::{NewKey, Scope, register_key, sha256_hex};
        let token = format!("cctui_u_{kind}-{}", Uuid::new_v4());
        let label = (kind == "plugin").then_some("plugin:ghreview");
        let new = NewKey {
            user_id,
            key_hash: &sha256_hex(&token),
            key_preview: None,
            label,
            kind,
            machine_id: None,
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        };
        let grant: Vec<Scope> = scopes.iter().filter_map(|s| Scope::parse(s)).collect();
        register_key(pool, new, cctui_server_kernel::key_authority::Grant::fixture(grant, None))
            .await
            .unwrap();
        cctui_server_kernel::auth::AuthConfig::new(Vec::new(), pool.clone())
            .validate(&token)
            .await
            .expect("the key resolves")
    }

    fn approver(user_id: Uuid) -> AuthContext {
        AuthContext {
            user_id,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: std::collections::BTreeSet::new(),
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn any_person_key_may_approve_a_device_login() {
        let name = "any_person_key_may_approve_a_device_login";
        let Some(pool) = test_pool(name).await else { return };
        let (_, user_id) = seed(&pool, &super::generate_user_code(), Duration::minutes(10)).await;

        let full = key(&pool, user_id, "user", &["read", "dispatch"]).await;
        let narrowed = key(&pool, user_id, "user", &["read"]).await;
        for (what, ctx) in [("full", &full), ("narrowed", &narrowed)] {
            assert!(super::may_approve(&pool, ctx).await.is_ok(), "{what}");
        }

        let plugin = key(&pool, user_id, "plugin", &["read", "dispatch"]).await;
        let dispatcher = key(&pool, user_id, "dispatcher", &["read", "dispatch"]).await;
        let machine = key(&pool, user_id, "machine", &["read", "dispatch"]).await;
        let unregistered = AuthContext { key_id: Uuid::new_v4(), ..full.clone() };
        for (what, ctx) in [
            ("plugin", plugin),
            ("dispatcher", dispatcher),
            ("machine", machine),
            ("without an auth_keys row", unregistered),
        ] {
            let err = super::may_approve(&pool, &ctx).await.expect_err(what);
            assert_eq!(err.status(), StatusCode::FORBIDDEN, "{what}");
        }
    }

    struct Pending {
        id: Uuid,
        user_id: Uuid,
        code: String,
        device_code: String,
    }

    async fn pending(pool: &sqlx::PgPool) -> Pending {
        let code = super::generate_user_code();
        let (id, user_id) = seed(pool, &code, Duration::minutes(10)).await;
        let device_code = cctui_server_kernel::auth::mint_secret();
        sqlx::query("UPDATE device_auth_requests SET device_code_hash = $2 WHERE id = $1")
            .bind(id)
            .bind(cctui_server_kernel::auth::sha256_hex(&device_code))
            .execute(pool)
            .await
            .unwrap();
        Pending { id, user_id, code, device_code }
    }

    async fn primary(pool: &sqlx::PgPool, user_id: Uuid) -> AuthContext {
        let ctx = key(pool, user_id, "user", &["read", "dispatch"]).await;
        sqlx::query(
            "UPDATE users SET key_hash = (SELECT key_hash FROM auth_keys WHERE id = $2) \
             WHERE id = $1",
        )
        .bind(user_id)
        .bind(ctx.key_id)
        .execute(pool)
        .await
        .unwrap();
        ctx
    }

    async fn poll(
        pool: &sqlx::PgPool,
        request: &Pending,
    ) -> Result<super::DeviceAuthPoll, cctui_server_kernel::error::AppError> {
        sqlx::query("UPDATE device_auth_requests SET last_polled_at = NULL WHERE id = $1")
            .bind(request.id)
            .execute(pool)
            .await
            .unwrap();
        let host = cctui_server_kernel::test_support::TestHost::new(pool.clone());
        let body = super::DeviceAuthPollRequest { device_code: request.device_code.clone() };
        super::poll(
            axum::extract::State(host),
            super::PeerAddr(None),
            axum::http::HeaderMap::new(),
            axum::Json(body),
        )
        .await
        .map(|axum::Json(polled)| polled)
    }

    async fn stored(pool: &sqlx::PgPool, token: &str) -> (String, Vec<String>) {
        let hash = cctui_server_kernel::auth::sha256_hex(token);
        let kind = sqlx::query_scalar("SELECT kind FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .fetch_one(pool)
            .await
            .unwrap();
        let scopes = sqlx::query_scalar(
            "SELECT a.scope FROM key_acls a JOIN auth_keys k ON k.id = a.key_id \
             WHERE k.key_hash = $1 ORDER BY a.scope",
        )
        .bind(&hash)
        .fetch_all(pool)
        .await
        .unwrap();
        (kind, scopes)
    }

    #[tokio::test]
    async fn an_approved_code_can_be_claimed_exactly_once() {
        let name = "an_approved_code_can_be_claimed_exactly_once";
        let Some(pool) = test_pool(name).await else { return };
        let request = pending(&pool).await;
        let approver = primary(&pool, request.user_id).await;

        assert_eq!(super::set_decision(&pool, &request.code, &approver, true).await.unwrap(), 1);
        assert_eq!(
            super::set_decision(&pool, &request.code, &approver, true).await.unwrap(),
            0,
            "a decided request cannot be decided again"
        );
        let first = poll(&pool, &request).await.unwrap();
        assert_eq!(first.status, DeviceAuthStatus::Approved);
        let token = first.token.expect("the first poll gets the key");
        assert!(token.starts_with("cctui_u_"));
        let (kind, scopes) = stored(&pool, &token).await;
        assert_eq!(kind, "device", "a primary key's approval yields a sign-in");
        assert_eq!(scopes, ["dispatch", "read"], "a device key gets the user's ceiling, no more");

        let again = poll(&pool, &request).await.unwrap();
        assert_eq!(again.status, DeviceAuthStatus::Expired, "the claim is one-time");
        assert!(again.token.is_none());
    }

    /// A mint that fails must not spend the approval: the poll claims and mints
    /// in one transaction, so its rollback leaves the request claimable again.
    #[tokio::test]
    async fn a_failed_mint_leaves_the_approval_claimable() {
        let name = "a_failed_mint_leaves_the_approval_claimable";
        let Some(pool) = test_pool(name).await else { return };
        let request = pending(&pool).await;
        let approver = primary(&pool, request.user_id).await;
        let marker = format!("fail-{}", Uuid::new_v4().simple());
        sqlx::query("UPDATE device_auth_requests SET client_name = $2 WHERE id = $1")
            .bind(request.id)
            .bind(&marker)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(super::set_decision(&pool, &request.code, &approver, true).await.unwrap(), 1);

        let trigger = format!("device_mint_{marker}").replace('-', "_");
        for ddl in [
            format!(
                "CREATE FUNCTION {trigger}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
                 IF NEW.label = 'device: {marker}' THEN RAISE EXCEPTION 'injected'; END IF; \
                 RETURN NEW; END $$"
            ),
            format!(
                "CREATE TRIGGER {trigger} BEFORE INSERT ON user_tokens \
                 FOR EACH ROW EXECUTE FUNCTION {trigger}()"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(ddl)).execute(&pool).await.unwrap();
        }
        let failed = poll(&pool, &request).await;
        for ddl in
            [format!("DROP TRIGGER {trigger} ON user_tokens"), format!("DROP FUNCTION {trigger}()")]
        {
            sqlx::query(sqlx::AssertSqlSafe(ddl)).execute(&pool).await.unwrap();
        }
        assert!(failed.is_err(), "the injected mint failure reaches the device");

        let claimed_at: Option<chrono::DateTime<Utc>> =
            sqlx::query_scalar("SELECT claimed_at FROM device_auth_requests WHERE id = $1")
                .bind(request.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(claimed_at.is_none(), "a failed mint left the request claimed");

        let retried = poll(&pool, &request).await.unwrap();
        assert_eq!(retried.status, DeviceAuthStatus::Approved, "the approval survived");
        assert!(retried.token.is_some_and(|t| t.starts_with("cctui_u_")));
    }

    async fn expiries(pool: &sqlx::PgPool, token: &str) -> [Option<chrono::DateTime<Utc>>; 2] {
        let hash = cctui_server_kernel::auth::sha256_hex(token);
        let key = sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .fetch_one(pool)
            .await
            .unwrap();
        let token = sqlx::query_scalar("SELECT expires_at FROM user_tokens WHERE token_hash = $1")
            .bind(&hash)
            .fetch_one(pool)
            .await
            .unwrap();
        [key, token]
    }

    /// Counted from the approval, not the claim, and not cut short by an
    /// approver that ends sooner.
    #[tokio::test]
    async fn a_device_key_lasts_thirty_days_from_its_approval() {
        let name = "a_device_key_lasts_thirty_days_from_its_approval";
        let Some(pool) = test_pool(name).await else { return };
        assert_eq!(super::DEVICE_KEY_DAYS, 30);
        let request = pending(&pool).await;
        let approver = primary(&pool, request.user_id).await;
        sqlx::query("UPDATE auth_keys SET expires_at = now() + interval '1 hour' WHERE id = $1")
            .bind(approver.key_id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(super::set_decision(&pool, &request.code, &approver, true).await.unwrap(), 1);
        let approved_at: chrono::DateTime<Utc> = sqlx::query_scalar(
            "UPDATE device_auth_requests SET approved_at = now() - interval '8 minutes' \
             WHERE id = $1 RETURNING approved_at",
        )
        .bind(request.id)
        .fetch_one(&pool)
        .await
        .unwrap();

        let token = poll(&pool, &request).await.unwrap().token.expect("the device key");
        let expected = Some(approved_at + Duration::days(super::DEVICE_KEY_DAYS));
        assert_eq!(expiries(&pool, &token).await, [expected, expected]);
    }

    /// The device holds what the approver authorized, what that key still
    /// holds and what the account still allows, all read at the claim.
    #[tokio::test]
    async fn a_device_sign_in_holds_the_approval_within_the_current_grant_and_ceiling() {
        let name = "a_device_sign_in_holds_the_approval_within_the_current_grant_and_ceiling";
        let Some(pool) = test_pool(name).await else { return };

        let request = pending(&pool).await;
        let narrowed = key(&pool, request.user_id, "user", &["read"]).await;
        super::may_approve(&pool, &narrowed).await.expect("a narrowed key approves");
        assert_eq!(super::set_decision(&pool, &request.code, &narrowed, true).await.unwrap(), 1);
        let token = poll(&pool, &request).await.unwrap().token.expect("the device key");
        assert_eq!(stored(&pool, &token).await, ("device".to_owned(), vec!["read".to_owned()]));

        let request = pending(&pool).await;
        let full = key(&pool, request.user_id, "user", &["read", "dispatch"]).await;
        assert_eq!(super::set_decision(&pool, &request.code, &full, true).await.unwrap(), 1);
        sqlx::query("DELETE FROM user_acls WHERE user_id = $1 AND scope = 'read'")
            .bind(request.user_id)
            .execute(&pool)
            .await
            .unwrap();
        let token = poll(&pool, &request).await.unwrap().token.expect("the device key");
        assert_eq!(
            stored(&pool, &token).await,
            ("device".to_owned(), vec!["dispatch".to_owned()]),
            "the ceiling narrowed between approval and claim"
        );
    }

    /// The approval page can only warn about an unexpected device if the server
    /// kept something the requester did not choose.
    #[tokio::test]
    async fn the_requester_address_and_agent_reach_the_approval_page() {
        let name = "the_requester_address_and_agent_reach_the_approval_page";
        let Some(pool) = test_pool(name).await else { return };
        let code = super::generate_user_code();
        sqlx::query(
            "INSERT INTO device_auth_requests (device_code_hash, user_code, client_name, \
             expires_at, client_ip, user_agent) \
             VALUES ($1, $2, 'cctui on your-laptop', now() + interval '10 minutes', \
             '203.0.113.7', 'cctui/0.23')",
        )
        .bind(format!("hash-{}", Uuid::new_v4()))
        .bind(&code)
        .execute(&pool)
        .await
        .unwrap();

        let row = sqlx::query_as::<_, RequestRow>(super::SELECT_BY_USER_CODE)
            .bind(&code)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.client_ip.as_deref(), Some("203.0.113.7"));
        assert_eq!(row.user_agent.as_deref(), Some("cctui/0.23"));
        assert!(row.created_at <= Utc::now());
    }

    #[tokio::test]
    async fn an_expired_code_is_neither_approvable_nor_claimable() {
        let name = "an_expired_code_is_neither_approvable_nor_claimable";
        let Some(pool) = test_pool(name).await else { return };
        let code = super::generate_user_code();
        let (id, user_id) = seed(&pool, &code, Duration::seconds(-1)).await;

        assert_eq!(super::set_decision(&pool, &code, &approver(user_id), true).await.unwrap(), 0);
        let _ = sqlx::query(
            "UPDATE device_auth_requests SET approved_at = now(), approved_by = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(user_id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(!super::claim(&pool, id).await.unwrap(), "expiry outranks approval");
    }

    #[tokio::test]
    async fn a_denied_code_stays_denied() {
        let name = "a_denied_code_stays_denied";
        let Some(pool) = test_pool(name).await else { return };
        let code = super::generate_user_code();
        let (id, user_id) = seed(&pool, &code, Duration::minutes(10)).await;

        assert_eq!(super::set_decision(&pool, &code, &approver(user_id), false).await.unwrap(), 1);
        assert_eq!(super::set_decision(&pool, &code, &approver(user_id), true).await.unwrap(), 0);
        assert!(!super::claim(&pool, id).await.unwrap());
    }

    #[test]
    fn a_claimed_or_expired_request_is_dead_whatever_else_it_is() {
        let now = Utc::now();
        let mut r = row();
        assert_eq!(r.status(now), DeviceAuthStatus::Pending);
        r.approved_at = Some(now);
        assert_eq!(r.status(now), DeviceAuthStatus::Approved);
        r.claimed_at = Some(now);
        assert_eq!(r.status(now), DeviceAuthStatus::Expired);
        r.claimed_at = None;
        r.expires_at = now - Duration::seconds(1);
        assert_eq!(r.status(now), DeviceAuthStatus::Expired);
        r.denied_at = Some(now);
        assert_eq!(r.status(now), DeviceAuthStatus::Denied);
    }
}
