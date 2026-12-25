//! Enrolled-dispatcher ↔ Server contract surface (finishing).
//!
//! Peer of [`crate::targets::daemon`]. A standalone executor service
//! (cctui-dispatcher-kube / -docker) enrolls once, then dials out:
//!   * `POST /api/v1/dispatcher/enroll` — user token mints a dispatcher
//!     identity row (id, kind, enrollment key). Key returned ONCE.
//!   * `POST /api/v1/dispatcher/auth`   — dispatcher key → confirms identity.
//!   * `GET  /api/v1/dispatcher/ws`     — long-lived bidirectional WS. The
//!     dispatcher sends [`DispatcherFrameUp`]; the server sends
//!     [`DispatcherFrameDown`] (Dispatch/Status/Cancel).
//!
//! The server only forwards a [`cctui_proto::ws::WireDispatchSpec`]; the
//! executor binary lifts the machine key / payload semantics on its side.

use crate::dispatchers::enrolled;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::{Extension, Json, response};
use cctui_proto::api::enroll::EnrollDispatcherResponse;
use cctui_proto::api::{DaemonAuthRequest, DaemonAuthResponse};
use cctui_proto::ws::{DispatcherFrameDown, DispatcherFrameUp};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::context::DispatchCore;
use cctui_server_kernel::auth::{
    AuthContext, CredentialCheck, Keepalive, Scope, Standing, machine_token, mint_secret,
    sha256_hex, token_preview,
};
use cctui_server_kernel::error::AppError;

/// Execution transport plus optional replica-presence bookkeeping.
pub trait DispatcherContext: DispatchCore {
    fn register_dispatcher_presence(
        &self,
        id: Uuid,
    ) -> impl std::future::Future<Output = ()> + Send;
    fn unregister_dispatcher_presence(
        &self,
        id: Uuid,
    ) -> impl std::future::Future<Output = ()> + Send;
    /// A dispatch reported unconfirmed was placed after all: emit `notice` and
    /// supersede the unconfirmed notice. Hosts without notifications ignore it.
    fn dispatch_reconciled(
        &self,
        _notice: crate::dispatch::DispatchNotification,
    ) -> impl std::future::Future<Output = ()> + Send {
        async {}
    }
}

/// Evict a dispatcher whose WS yields no frame of any kind — data, ping, or pong
/// — within this window. Measured by frame arrival, not data-message completion,
/// so a slow peer still answering pings mid-transfer is not evicted;
/// mirrors the daemon path and its half-open guarantee.
const DISPATCHER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(1);
const DISPATCHER_LIVENESS_CHECK: std::time::Duration = std::time::Duration::from_secs(10);

// ---- /api/v1/dispatcher/enroll ----

#[derive(Deserialize)]
pub struct EnrollRequest {
    pub name: String,
    /// Reported by the binary: `kubernetes` | `docker` | `http`. Free-form;
    /// recorded as-is for display/liveness only — the server never branches on
    /// it (the executor owns runtime semantics).
    #[serde(default)]
    pub kind: Option<String>,
    /// Optional OAuth account name to bind as the dispatcher's default.
    /// Resolved to `accounts.id` for the enrolling user; a
    /// dispatch with no explicit account routes through it.
    #[serde(default)]
    pub account: Option<String>,
    /// Optional provider hint disambiguating an account name shared across
    /// providers. Recorded as `default_account_provider`.
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional account-pool name to bind instead: a dispatch naming no
    /// account then elects a member per dispatch rather than riding one
    /// credential until it refuses. Ignored when `account` is also given —
    /// the account is the more specific instruction.
    #[serde(default)]
    pub pool: Option<String>,
}

/// `POST /api/v1/dispatcher/enroll` — user token mints a dispatcher identity.
/// The key is returned ONCE and only its hash + a preview are persisted (same
/// discipline as the machine enroll).
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn enroll<S: DispatchCore + crate::hooks::DispatchAccountStore>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    headers: HeaderMap,
    Json(req): Json<EnrollRequest>,
) -> Result<Json<EnrollDispatcherResponse>, AppError> {
    ctx.requires(Scope::Enroll)
        .map_err(|s| AppError::new(s, crate::targets::enrollment::ENROLL_REQUIRED))?;
    let user_id = ctx.user_id;

    let name = req.name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request("name required"));
    }
    // Checked here for an early answer; the insert checks it again under the lock.
    {
        let mut conn = state.pool().acquire().await?;
        refuse_taken_name(&mut conn, state.dispatcher_registry(), &ctx, name).await?;
    }

    let dispatcher_id = Uuid::new_v4();
    let secret = mint_secret();
    let token = machine_token(&secret);
    let key_hash = sha256_hex(&token);
    let kind = req.kind.as_deref().filter(|k| !k.trim().is_empty()).unwrap_or("http");

    let account = req.account.as_deref().map(str::trim).filter(|a| !a.is_empty());
    let provider = req.provider.as_deref().map(str::trim).filter(|p| !p.is_empty());
    let default_account_id = match account {
        Some(name) => Some(resolve_default_account(state.pool(), user_id, name, provider).await?),
        None => None,
    };

    // Only consulted when no account was named — the account is the more
    // specific instruction, so binding both is not an error, just a no-op here.
    let default_pool_id = match req
        .pool
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .filter(|_| default_account_id.is_none())
    {
        Some(pool_name) => Some(resolve_default_pool(&state, user_id, pool_name).await?),
        None => None,
    };

    let credential = crate::targets::enrollment::credential_hash(&headers)?;
    let enroller = crate::targets::enrollment::Enroller { ctx: &ctx, credential: &credential };
    let expires_at = insert_dispatcher(
        state.pool(),
        state.dispatcher_registry(),
        NewDispatcher {
            id: dispatcher_id,
            user_id,
            name,
            kind,
            key_hash: &key_hash,
            key_preview: token_preview(&token),
            default_account_id,
            default_account_provider: provider,
            default_pool_id,
        },
        &enroller,
    )
    .await?;

    tracing::info!(%user_id, %dispatcher_id, name, kind, ?expires_at, "dispatcher enrolled");

    Ok(Json(EnrollDispatcherResponse {
        dispatcher_id,
        dispatcher_key: token,
        server_version: env!("CARGO_PKG_VERSION").to_owned(),
        expires_at,
    }))
}

/// Keeps these advisory-lock keys apart from every other user of the space.
const NAME_LOCK_CLASS: i32 = 0x6470_6e6d;

/// Hold `name` until the transaction ends: what [`refuse_taken_name`] finds
/// under the lock still stands when the name is written.
#[tracing::instrument(target = "otel", skip_all)]
pub(crate) async fn lock_name(conn: &mut sqlx::PgConnection, name: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
        .bind(NAME_LOCK_CLASS)
        .bind(name)
        .execute(conn)
        .await?;
    Ok(())
}

/// Refuse a name another dispatcher has, or that is reserved for somebody else.
///
/// The live name comes first: once that is ruled out, whoever had the name last
/// is on record for the second check.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub(crate) async fn refuse_taken_name(
    conn: &mut sqlx::PgConnection,
    registry: &crate::dispatchers::Registry,
    ctx: &AuthContext,
    name: &str,
) -> Result<(), AppError> {
    reject_live_name(conn, name).await?;
    refuse_reserved_name(conn, registry, ctx, name).await
}

/// Dispatcher names are globally unique among live (non-deleted)
/// dispatchers. Reject a name already in use up-front with a clear message,
/// rather than letting a re-enrollment under a DIFFERENT principal create a
/// shadow row — owner-scoped resolution then routes the caller to one row
/// while the live WS connection is on the other → "dispatcher offline" 502 on
/// every dispatch. Matches the `dispatchers_name_live` unique index; the INSERT
/// still catches the race via 23505.
#[tracing::instrument(target = "otel", skip_all)]
async fn reject_live_name(conn: &mut sqlx::PgConnection, name: &str) -> Result<(), AppError> {
    let name_taken: Option<(Uuid,)> = sqlx::query_as(
        "SELECT user_id FROM dispatchers WHERE name = $1 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(name)
    .fetch_optional(conn)
    .await?;
    if name_taken.is_some() {
        return Err(AppError::conflict(format!(
            "a dispatcher named {name:?} is already enrolled; delete it first or choose another name"
        )));
    }
    Ok(())
}

/// How long after a delete its owner may enroll a configured name again.
/// Longer ago, the name may have been configured since for something else.
const RENEWAL_WINDOW: std::time::Duration = std::time::Duration::from_hours(1);

/// Refuse a name that is already spoken for: a configured dispatcher's, or one
/// another user's dispatch policy lists. The last owner may use a listed name
/// again, and a configured one shortly after giving it up, as a renewal of the
/// key does; an admin may take any.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn refuse_reserved_name(
    conn: &mut sqlx::PgConnection,
    registry: &crate::dispatchers::Registry,
    ctx: &AuthContext,
    name: &str,
) -> Result<(), AppError> {
    let Some(uid) = ctx.owner_filter() else { return Ok(()) };
    // Whether the caller had the name last, and whether that is only just over.
    let had_it: Option<(bool, bool)> = sqlx::query_as(
        "SELECT user_id = $2, deleted_at > now() - make_interval(secs => $3) FROM dispatchers \
         WHERE name = $1 AND deleted_at IS NOT NULL ORDER BY deleted_at DESC LIMIT 1",
    )
    .bind(name)
    .bind(uid)
    .bind(RENEWAL_WINDOW.as_secs_f64())
    .fetch_optional(&mut *conn)
    .await?;
    let (last_owner, renewing) = had_it.unwrap_or_default();
    if registry.get(name).is_ok() && !(last_owner && renewing) {
        return Err(AppError::conflict(format!(
            "{name:?} is a dispatcher this server is configured with; choose another name or ask \
             an admin to enroll it"
        )));
    }
    if last_owner {
        return Ok(());
    }
    let granted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM dispatch_policies \
                         WHERE $1 = ANY(dispatchers) AND user_id <> $2)",
    )
    .bind(name)
    .bind(uid)
    .fetch_one(conn)
    .await?;
    if granted {
        return Err(AppError::conflict(format!(
            "another user's dispatch policy names {name:?}; choose another name or ask an admin \
             to enroll it"
        )));
    }
    Ok(())
}

/// Resolve a default-account binding to an account id the caller owns. The
/// provider hint (when given) disambiguates a name shared across providers;
/// absent it, we take the single matching row and 409 on ambiguity so the
/// binding is never silently wrong. A named account that doesn't resolve is
/// a 404 — the operator typo'd it.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id, provider = ?provider))]
async fn resolve_default_account(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    name: &str,
    provider: Option<&str>,
) -> Result<Uuid, AppError> {
    // The binding points at the identity (`accounts.id`); the
    // provider hint filters via the identity's provider rows. DISTINCT
    // because a multi-provider identity is still ONE binding target.
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT a.id \
         FROM accounts a JOIN account_providers ap ON ap.account_id = a.id \
         WHERE a.user_id = $1 AND a.name = $2 \
           AND ($3::text IS NULL OR ap.provider = $3)",
    )
    .bind(user_id)
    .bind(name)
    .bind(provider)
    .fetch_all(pool)
    .await?;
    match rows.as_slice() {
        [] => Err(AppError::not_found(format!("no account named {name:?}"))),
        [(id,)] => Ok(*id),
        _ => Err(AppError::conflict(format!(
            "account {name:?} exists for multiple providers; pass --provider"
        ))),
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn resolve_default_pool(
    state: &impl crate::hooks::DispatchAccountStore,
    user_id: Uuid,
    pool_name: &str,
) -> Result<Uuid, AppError> {
    Ok(crate::hooks::DispatchAccountStore::account_pool_by_name(state, user_id, pool_name)
        .await?
        .ok_or_else(|| AppError::not_found(format!("no account pool named {pool_name:?}")))?
        .id)
}

struct NewDispatcher<'a> {
    id: Uuid,
    user_id: Uuid,
    name: &'a str,
    kind: &'a str,
    key_hash: &'a str,
    key_preview: String,
    default_account_id: Option<Uuid>,
    default_account_provider: Option<&'a str>,
    default_pool_id: Option<Uuid>,
}

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(dispatcher_id = %row.id, user_id = %row.user_id)
)]
/// Write the dispatcher and its key in one transaction with the grant;
/// returns the key's expiry.
async fn insert_dispatcher(
    pool: &sqlx::PgPool,
    registry: &crate::dispatchers::Registry,
    row: NewDispatcher<'_>,
    enroller: &crate::targets::enrollment::Enroller<'_>,
) -> Result<Option<DateTime<Utc>>, AppError> {
    let mut tx = pool.begin().await?;
    lock_name(&mut tx, row.name).await?;
    refuse_taken_name(&mut tx, registry, enroller.ctx, row.name).await?;
    let grant = crate::targets::enrollment::enrollment_grant(
        &mut tx,
        enroller,
        cctui_server_kernel::key_authority::Enrollee::Dispatcher,
    )
    .await?;
    let expires_at = grant.expires_at();
    sqlx::query(
        "INSERT INTO dispatchers \
           (id, user_id, name, kind, key_hash, key_preview, \
            default_account_id, default_account_provider, default_pool_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(row.id)
    .bind(row.user_id)
    .bind(row.name)
    .bind(row.kind)
    .bind(row.key_hash)
    .bind(&row.key_preview)
    .bind(row.default_account_id)
    .bind(row.default_account_provider)
    .bind(row.default_pool_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| AppError::or_conflict(e, "a dispatcher with that name already exists"))?;
    cctui_server_kernel::auth::register_key(
        &mut *tx,
        cctui_server_kernel::auth::NewKey {
            user_id: row.user_id,
            key_hash: row.key_hash,
            key_preview: Some(&row.key_preview),
            label: Some(row.name),
            kind: "dispatcher",
            machine_id: None,
            dispatcher_id: Some(row.id),
            session_id: None,
            passkey_id: None,
        },
        grant,
    )
    .await?;
    tx.commit().await?;
    Ok(expires_at)
}

// ---- /api/v1/dispatcher/auth ----

/// Authenticate an enrolled dispatcher before opening its WebSocket.
///
/// Reuses the daemon auth shapes; the dispatcher id is returned in `machine_id`.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn auth<S: DispatchCore>(
    State(state): State<S>,
    Json(req): Json<DaemonAuthRequest>,
) -> Result<Json<DaemonAuthResponse>, AppError> {
    let (dispatcher_id, user_id) = resolve_dispatcher_key(&state, &req.machine_key)
        .await
        .ok_or_else(|| AppError::new(StatusCode::UNAUTHORIZED, "invalid dispatcher key"))?;
    let key_expires_at: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE key_hash = $1")
            .bind(sha256_hex(&req.machine_key))
            .fetch_optional(state.pool())
            .await?
            .flatten();
    let day = Utc::now() + chrono::Duration::hours(24);
    Ok(Json(DaemonAuthResponse {
        session_token: req.machine_key,
        expires_at: key_expires_at.map_or(day, |at| at.min(day)),
        machine_id: dispatcher_id,
        user_id,
        capabilities: cctui_proto::capability::ALL.iter().map(|c| (*c).to_owned()).collect(),
    }))
}

// ---- /api/v1/dispatcher/ws ----

#[tracing::instrument(target = "otel", skip_all)]
pub async fn ws<C: DispatcherContext>(
    ws: WebSocketUpgrade,
    State(state): State<C>,
    headers: HeaderMap,
) -> Result<response::Response, StatusCode> {
    let token = ws_credential(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let (dispatcher_id, user_id) =
        resolve_dispatcher_key(&state, &token).await.ok_or(StatusCode::UNAUTHORIZED)?;
    let key = DispatcherKey { pool: state.pool().clone(), key: token, dispatcher_id, user_id };
    Ok(ws.on_upgrade(move |socket| handle(socket, state, key)).into_response())
}

/// How often the server pings a dispatcher and re-checks its key.
const DISPATCHER_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(20);

/// The key a dispatcher socket was admitted with: it holds while it still
/// resolves to the same dispatcher and owner.
pub(crate) struct DispatcherKey {
    pub(crate) pool: sqlx::PgPool,
    pub(crate) key: String,
    pub(crate) dispatcher_id: Uuid,
    pub(crate) user_id: Uuid,
}

impl CredentialCheck for DispatcherKey {
    async fn standing(&self) -> Standing {
        let resolved = live_dispatcher(&self.pool, &self.key).await;
        Standing::of(resolved, &(self.dispatcher_id, self.user_id))
    }
}

/// The dispatcher key from `Authorization: Bearer`. Header only — a `?token=`
/// query parameter leaks the key into proxy and access logs.
fn ws_credential(headers: &HeaderMap) -> Option<String> {
    cctui_server_kernel::auth::bearer(headers).filter(|t| !t.is_empty()).map(str::to_string)
}

async fn resolve_dispatcher_key(state: &impl DispatchCore, key: &str) -> Option<(Uuid, Uuid)> {
    live_dispatcher(state.pool(), key).await.ok().flatten()
}

/// Resolve a dispatcher key to `(dispatcher_id, user_id)`.
///
/// It reads `dispatchers` rather than `AuthConfig::validate`, so a key whose
/// `auth_keys` row was revoked or has expired is refused here too, as are revoked dispatchers
/// and disabled or revoked owners.
#[tracing::instrument(target = "otel", skip_all)]
pub(crate) async fn live_dispatcher(
    pool: &sqlx::PgPool,
    key: &str,
) -> Result<Option<(Uuid, Uuid)>, sqlx::Error> {
    sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT d.id, d.user_id FROM dispatchers d \
         JOIN users u ON u.id = d.user_id \
         WHERE d.key_hash = $1 AND d.revoked_at IS NULL AND d.deleted_at IS NULL \
         AND u.revoked_at IS NULL AND u.disabled_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM auth_keys k WHERE k.key_hash = d.key_hash \
                         AND (k.revoked_at IS NOT NULL OR k.expires_at <= now()))",
    )
    .bind(sha256_hex(key))
    .fetch_optional(pool)
    .await
}

enum Inbound {
    Data(String),
    Skip,
    Done,
    Idle,
}

/// One poll of the inbound WS: the next frame, or a liveness-ticker tick. Any
/// yielded frame — including a ping/pong tungstenite surfaces mid data-message —
/// refreshes `last_frame`, so liveness tracks frame arrival rather than
/// data-message completion. `stream.next()` is cancel-safe, so dropping
/// it on a ticker tick loses nothing.
async fn next_inbound<S>(
    stream: &mut S,
    last_frame: &mut tokio::time::Instant,
    liveness: &mut tokio::time::Interval,
    timeout: std::time::Duration,
) -> Inbound
where
    S: futures_util::Stream<Item = Result<Message, axum::Error>> + Unpin,
{
    tokio::select! {
        item = stream.next() => match item {
            Some(Ok(msg)) => {
                *last_frame = tokio::time::Instant::now();
                match msg {
                    Message::Text(t) => Inbound::Data(t.to_string()),
                    Message::Binary(b) => Inbound::Data(String::from_utf8_lossy(&b).to_string()),
                    Message::Close(_) => Inbound::Done,
                    _ => Inbound::Skip,
                }
            }
            Some(Err(_)) | None => Inbound::Done,
        },
        _ = liveness.tick() => {
            if last_frame.elapsed() >= timeout { Inbound::Idle } else { Inbound::Skip }
        }
    }
}

#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %key.dispatcher_id))]
async fn handle(socket: WebSocket, state: impl DispatcherContext, key: DispatcherKey) {
    let dispatcher_id = key.dispatcher_id;
    let (mut sink, stream) = socket.split();
    let (mut keepalive, lapse) = Keepalive::new(DISPATCHER_KEEPALIVE, key);
    let mut stream = stream.take_until(Box::pin(lapse.wait()));
    let (tx, mut rx) = mpsc::channel::<DispatcherFrameDown>(64);

    // Newest connection wins (mirrors the daemon hub); registered with the
    // bus.
    state.bus().register_dispatcher(dispatcher_id, tx.clone());
    // What an earlier connection announced must not outlive it: this one
    // re-announces right after its hello.
    let pool = state.pool();
    if let Err(err) = enrolled::clear_features(pool, dispatcher_id).await {
        tracing::warn!(%dispatcher_id, %err, "dispatcher features not cleared");
    }
    // Replica-aware presence: record this pod as the WS owner so a
    // peer replica can forward dispatches here instead of reporting offline.
    state.register_dispatcher_presence(dispatcher_id).await;
    bump_last_seen(&state, dispatcher_id).await;
    crate::targets::dispatcher_liveness::record_and_broadcast_dispatcher(
        &state,
        dispatcher_id,
        cctui_proto::models::MachineLiveness::Online,
    );

    // Outbound pump: forward DispatcherFrameDown frames + a periodic Ping so the
    // dispatcher always hears from us within its liveness window.
    let outbound = tokio::spawn(async move {
        loop {
            tokio::select! {
                frame = rx.recv() => {
                    let Some(frame) = frame else { break };
                    let Ok(json) = serde_json::to_string(&frame) else { continue };
                    if sink.send(Message::Text(json.into())).await.is_err() {
                        break;
                    }
                }
                () = keepalive.tick() => {
                    if keepalive.close_if_lapsed(&mut sink).await
                        || sink.send(Message::Ping(Vec::new().into())).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    // Inbound loop.
    let mut last_frame = tokio::time::Instant::now();
    let mut liveness = tokio::time::interval(DISPATCHER_LIVENESS_CHECK);
    liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    liveness.tick().await;
    loop {
        let payload = match next_inbound(
            &mut stream,
            &mut last_frame,
            &mut liveness,
            DISPATCHER_READ_TIMEOUT,
        )
        .await
        {
            Inbound::Data(payload) => payload,
            Inbound::Skip => continue,
            Inbound::Done => break,
            Inbound::Idle => {
                tracing::warn!(%dispatcher_id, "dispatcher WS idle past read timeout — evicting");
                break;
            }
        };
        let frame: DispatcherFrameUp = match serde_json::from_str(&payload) {
            Ok(f) => f,
            Err(err) => {
                tracing::warn!(%err, "bad dispatcher frame");
                continue;
            }
        };
        process_frame(&state, dispatcher_id, frame).await;
    }

    // Cleanup: only drop the entry if it is STILL OURS (reconnect race) —
    // the bus's `unregister_dispatcher` applies the same-channel
    // guard. The presence row mirrors it, with its own pod guard for the
    // cross-pod twin of the same race.
    if state.bus().unregister_dispatcher(dispatcher_id, &tx) {
        state.unregister_dispatcher_presence(dispatcher_id).await;
    }
    outbound.abort();
}

#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %dispatcher_id))]
async fn process_frame(
    state: &impl DispatcherContext,
    dispatcher_id: Uuid,
    frame: DispatcherFrameUp,
) {
    // collapsible_match's suggested guard would move `frame` out of the scrutinee.
    #[allow(clippy::collapsible_match)]
    match frame {
        DispatcherFrameUp::Hello { kind, version } => {
            tracing::info!(%dispatcher_id, %kind, %version, "dispatcher hello");
            bump_last_seen(state, dispatcher_id).await;
            crate::targets::dispatcher_liveness::record_and_broadcast_dispatcher(
                state,
                dispatcher_id,
                cctui_proto::models::MachineLiveness::Online,
            );
        }
        DispatcherFrameUp::Heartbeat { .. } => {
            bump_last_seen(state, dispatcher_id).await;
            crate::targets::dispatcher_liveness::record_and_broadcast_dispatcher(
                state,
                dispatcher_id,
                cctui_proto::models::MachineLiveness::Online,
            );
        }
        DispatcherFrameUp::Capabilities { features } => {
            tracing::info!(%dispatcher_id, ?features, "dispatcher capabilities");
            let recorded = enrolled::record_features(state.pool(), dispatcher_id, &features);
            if let Err(err) = recorded.await {
                tracing::warn!(%dispatcher_id, %err, "dispatcher features not recorded");
            }
        }
        // A dispatch reply nobody awaits any more is late or replayed after a
        // reconnect: it settles its pending dispatch instead of being dropped.
        DispatcherFrameUp::DispatchResult { request_id, .. } => {
            let reply = frame.clone();
            if !state.bus().resolve_dispatcher_reply(request_id, frame) {
                reconcile_reply(state, dispatcher_id, &reply).await;
            }
        }
        DispatcherFrameUp::StatusResult { request_id, .. }
        | DispatcherFrameUp::CancelResult { request_id, .. }
        | DispatcherFrameUp::DedupCheckResult { request_id, .. } => {
            if !state.bus().resolve_dispatcher_reply(request_id, frame) {
                tracing::debug!(%request_id, "dispatcher reply for unknown request (timed out?)");
            }
        }
        // Future #[non_exhaustive] variants are no-ops.
        _ => {}
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %dispatcher_id))]
async fn reconcile_reply(
    state: &impl DispatcherContext,
    dispatcher_id: Uuid,
    frame: &DispatcherFrameUp,
) {
    use crate::dispatch::{Reconciled, reconcile_unconfirmed, reconciled_notice};
    match reconcile_unconfirmed(state.pool(), dispatcher_id, frame).await {
        Ok(Reconciled::Unknown) => {
            tracing::debug!(%dispatcher_id, "dispatch reply for an already settled request");
        }
        Ok(Reconciled::Foreign) => {
            tracing::warn!(%dispatcher_id, "dispatch reply for a dispatch sent elsewhere refused");
        }
        Ok(Reconciled::Forwarded { dispatcher }) => {
            tracing::info!(%dispatcher_id, "unconfirmed dispatch reconciled as forwarded");
            if let Some(notice) = reconciled_notice(&dispatcher, frame) {
                state.dispatch_reconciled(notice).await;
            }
        }
        Ok(Reconciled::Refused) => {
            tracing::info!(%dispatcher_id, "unconfirmed dispatch reconciled as refused");
        }
        Err(err) => {
            tracing::warn!(%dispatcher_id, %err, "unconfirmed dispatch not reconciled");
        }
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %dispatcher_id))]
async fn bump_last_seen(state: &impl DispatchCore, dispatcher_id: Uuid) {
    if let Err(err) = sqlx::query("UPDATE dispatchers SET last_seen_at = now() WHERE id = $1")
        .bind(dispatcher_id)
        .execute(state.pool())
        .await
    {
        tracing::warn!(%err, %dispatcher_id, "dispatcher last_seen_at bump failed");
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::extract::ws::Message;
    use futures_util::Stream;

    use super::{Inbound, next_inbound};

    async fn drive<S>(mut stream: S, timeout: Duration, check: Duration) -> Inbound
    where
        S: Stream<Item = Result<Message, axum::Error>> + Unpin,
    {
        let mut last = tokio::time::Instant::now();
        let mut liveness = tokio::time::interval(check);
        liveness.tick().await;
        loop {
            match next_inbound(&mut stream, &mut last, &mut liveness, timeout).await {
                Inbound::Data(_) | Inbound::Skip => {}
                term @ (Inbound::Done | Inbound::Idle) => return term,
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn half_open_peer_is_evicted() {
        let stream = futures_util::stream::pending::<Result<Message, axum::Error>>();
        let out = drive(stream, Duration::from_millis(300), Duration::from_millis(25)).await;
        assert!(matches!(out, Inbound::Idle));
    }

    #[tokio::test(start_paused = true)]
    async fn slow_trickle_answering_pings_survives() {
        let stream = futures_util::stream::unfold(0u32, |i| async move {
            if i >= 12 {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            Some((Ok::<_, axum::Error>(Message::Pong(Vec::new().into())), i + 1))
        });
        let stream = Box::pin(stream);
        let out = drive(stream, Duration::from_millis(300), Duration::from_millis(25)).await;
        assert!(matches!(out, Inbound::Done));
    }

    fn headers_with(auth: &'static str) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers
            .insert(axum::http::header::AUTHORIZATION, axum::http::HeaderValue::from_static(auth));
        headers
    }

    #[test]
    fn ws_credential_reads_bearer_header() {
        assert_eq!(super::ws_credential(&headers_with("Bearer dkey-1")).as_deref(), Some("dkey-1"));
    }

    /// `?token=` is gone: a request carrying one and no header has no credential.
    #[test]
    fn ws_credential_ignores_a_query_token() {
        let req = axum::http::Request::builder()
            .uri("/api/v1/dispatcher/ws?token=legacy")
            .body(())
            .unwrap();
        assert!(super::ws_credential(req.headers()).is_none());
    }

    #[test]
    fn ws_credential_rejects_missing_or_non_bearer() {
        assert!(super::ws_credential(&axum::http::HeaderMap::new()).is_none());
        assert!(super::ws_credential(&headers_with("Basic abc")).is_none());
        assert!(super::ws_credential(&headers_with("Bearer ")).is_none());
    }
}
