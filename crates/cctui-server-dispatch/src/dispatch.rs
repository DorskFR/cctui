//! Shared dispatch preparation, policy, worker identity and forwarding.
use crate::dispatchers::enrolled::EnrolledDispatcher;
use crate::dispatchers::{DispatchError, DispatchSpec, Dispatcher};
use crate::hooks::{DispatchAccountResolution, DispatchAccountStore, DispatchMint};
use axum::Json;
use axum::http::StatusCode;
use cctui_proto::api::{ApiError, DispatchRequest, DispatchResponse};
use cctui_server_kernel::accounts_types::{AccountResolutionContext, MintContext, ProviderRow};
use cctui_server_kernel::auth::{AuthContext, Scope, machine_token, mint_secret, sha256_hex};
use cctui_server_kernel::key_authority::{DispatchIssuer, Grant, ServerIssuer};
use cctui_server_kernel::store::{chosen_mode, spawn_capabilities};
use tracing::Instrument;

/// What a dispatch notice reports; the host routes each event its own way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchEvent {
    Received,
    Forwarded,
    Failed,
    /// The caller's URL never took the result of a run.
    CallbackLost,
    /// The caller's URL is one the server may not post to.
    CallbackRefused,
}

/// Optional host notification; the full host retains its configured delivery.
pub struct DispatchNotification {
    pub event: DispatchEvent,
    pub session_id: String,
    pub title: String,
    pub message: String,
    /// `None` is the instance owner.
    pub owner: Option<uuid::Uuid>,
    /// A session row exists to open.
    pub registered: bool,
}

/// Execution resources and explicit host side effects for dispatch preparation.
pub trait DispatchContext:
    AccountResolutionContext
    + MintContext
    + DispatchAccountResolution
    + DispatchMint
    + DispatchAccountStore
{
    fn dispatch_pool(&self) -> &sqlx::PgPool {
        MintContext::pool(self)
    }
    fn dispatch_bus(&self) -> &cctui_server_kernel::bus::Bus;
    fn dispatchers(&self) -> &crate::dispatchers::Registry;
    fn notify(&self, notification: DispatchNotification);
    fn cache_spawn_capability(&self, session: &str, capability: cctui_proto::api::SpawnCapability);
    fn spawn_default_capability(
        &self,
    ) -> impl std::future::Future<Output = cctui_proto::api::SpawnCapability> + Send;
    /// When it wrote a new callback; `None` without one, or when the session had it.
    fn register_completion_webhook(
        &self,
        ctx: &AuthContext,
        req: &DispatchRequest,
        session: &str,
    ) -> impl std::future::Future<Output = Option<chrono::DateTime<chrono::Utc>>> + Send;
    fn remember_dispatch_context(
        &self,
        ctx: &AuthContext,
        req: &DispatchRequest,
        session: &str,
    ) -> impl std::future::Future<Output = ()> + Send;
}

fn bad_request(msg: impl Into<String>) -> (StatusCode, Json<ApiError>) {
    (StatusCode::BAD_REQUEST, Json(ApiError { error: msg.into() }))
}

/// Resolve a user's display name for notifications. Falls back to the raw uuid
/// (or `anonymous` for tokenless callers) so a notification always identifies
/// the caller even if the lookup misses.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = ?user_id))]
async fn caller_label(state: &impl DispatchContext, user_id: Option<uuid::Uuid>) -> String {
    let Some(uid) = user_id else {
        return "anonymous (admin token)".into();
    };
    sqlx::query_scalar::<_, String>("SELECT name FROM users WHERE id = $1")
        .bind(uid)
        .fetch_optional(state.dispatch_pool())
        .await
        .ok()
        .flatten()
        .map_or_else(|| uid.to_string(), |name| format!("{name} ({uid})"))
}

/// Best-effort one-line summary of what's being run, pulled from the opaque
/// payload. The dispatch payload carries no literal prompt — the actual prompt
/// lives in a named template (`prompt_file`) resolved worker-side — so we
/// surface the keys that identify the run: flow, prompt file, model, etc. The
/// full payload is shown separately; this is just a glanceable header. Returns
/// `(no recognized fields)` when none of the known keys are present.
fn summarize(payload: &serde_json::Value) -> String {
    let mut parts = Vec::new();
    for key in ["flow", "prompt_file", "model", "effort", "repo"] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str()) {
            parts.push(format!("{key}={s}"));
        }
    }
    // Common nested location for the target project/repo context.
    if let Some(proj) = payload.pointer("/context/project").and_then(|v| v.as_str()) {
        parts.push(format!("project={proj}"));
    }
    if parts.is_empty() { "(no recognized fields)".into() } else { parts.join("  ") }
}

/// The caller's single `dispatch` machine, which groups every dispatched
/// session. It holds no usable credential: workers authenticate with their own
/// ephemeral key, so the row's `key_hash` never resolves and any plaintext
/// `dispatch_key` an older replica wrote is cleared.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
async fn ensure_dispatch_machine(
    state: &impl DispatchContext,
    user_id: uuid::Uuid,
) -> Result<uuid::Uuid, sqlx::Error> {
    if let Some(id) = sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT id FROM machines \
         WHERE user_id = $1 AND kind = 'dispatch' AND deleted_at IS NULL \
         AND dispatch_key IS NULL AND key_hash LIKE 'retired:%' \
         ORDER BY first_seen_at LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(state.dispatch_pool())
    .await?
    {
        return Ok(id);
    }
    let machine_id = uuid::Uuid::new_v4();
    let id = sqlx::query_scalar(
        "INSERT INTO machines (id, user_id, name, key_hash, kind) \
         VALUES ($1, $2, 'dispatch', 'retired:' || $1::text, 'dispatch') \
         ON CONFLICT (user_id) WHERE kind = 'dispatch' AND deleted_at IS NULL \
         DO UPDATE SET dispatch_key = NULL, key_hash = 'retired:' || machines.id::text \
         RETURNING id",
    )
    .bind(machine_id)
    .bind(user_id)
    .fetch_one(state.dispatch_pool())
    .await?;
    tracing::debug!(%user_id, machine_id = %id, "resolved dispatch machine");
    Ok(id)
}

/// Who a dispatch acts as when it mints its worker key.
#[derive(Debug, Clone, Copy)]
pub enum Credential<'a> {
    /// The hash of the secret the caller presented, re-read under lock at mint.
    Presented(&'a str),
    /// The server acting on a user's behalf, within the acting scopes and that
    /// user's current ceiling.
    Server,
}

fn refused(status: StatusCode, error: &str) -> (StatusCode, Json<ApiError>) {
    (status, Json(ApiError { error: error.into() }))
}

const UNMANAGED_ISSUER: &str = "this credential predates managed keys and cannot issue a \
     worker; enroll the machine again or dispatch with a current key";

struct WorkerKey<'a> {
    machine_id: uuid::Uuid,
    session_id: &'a str,
    timeout_minutes: Option<u32>,
    dispatcher_id: Option<uuid::Uuid>,
}

fn mint_failed(e: &sqlx::Error) -> (StatusCode, Json<ApiError>) {
    tracing::error!("mint_ephemeral_dispatch_key failed: {e}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiError { error: "could not mint dispatch credential".into() }),
    )
}

/// The caller as it stands now, locked until `tx` ends, and its `auth_keys` row:
/// `None` for the server. A presented credential without one issues nothing.
async fn standing_issuer(
    tx: &mut sqlx::PgConnection,
    issuer: &AuthContext,
    credential: Credential<'_>,
) -> DispatchResult<(DispatchIssuer, Option<uuid::Uuid>)> {
    let (issuer, key_id) = match credential {
        Credential::Presented(hash) => {
            let standing =
                cctui_server_kernel::key_authority::lock_caller(tx, issuer, hash, issuer.user_id)
                    .await
                    .map_err(|e| mint_failed(&e))?
                    .ok_or_else(|| {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(ApiError { error: "this key is no longer valid".into() }),
                        )
                    })?;
            let key_id: Option<uuid::Uuid> =
                sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
                    .bind(hash)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|e| mint_failed(&e))?;
            let key_id = key_id.ok_or_else(|| refused(StatusCode::FORBIDDEN, UNMANAGED_ISSUER))?;
            (DispatchIssuer::Caller(standing), Some(key_id))
        }
        Credential::Server => {
            let server = ServerIssuer::lock(tx, issuer).await.map_err(|e| mint_failed(&e))?;
            (DispatchIssuer::Server(server), None)
        }
    };
    if !issuer.has(Scope::Dispatch) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ApiError { error: "this key no longer holds the dispatch scope".into() }),
        ));
    }
    Ok((issuer, key_id))
}

/// Mint a dispatched worker's machine key, bound to its pre-minted `session_id`
/// and the user's `dispatch` machine, so a leaked key authenticates only that
/// session. Returns the plaintext token to inject as `CCTUI_MACHINE_KEY`.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(
        user_id = %issuer.user_id,
        machine_id = %worker.machine_id,
        session_id = %worker.session_id,
    )
)]
async fn mint_ephemeral_dispatch_key(
    state: &impl DispatchContext,
    issuer: &AuthContext,
    credential: Credential<'_>,
    worker: &WorkerKey<'_>,
) -> DispatchResult<String> {
    // TTL = session deadline + grace. Fall back to a generous default when the
    // dispatch carries no timeout so the key still outlives a long run, then is
    // swept by the reaper. Grace covers post-deadline teardown/heartbeat.
    const GRACE_SECS: i64 = 30 * 60;
    const DEFAULT_TTL_SECS: i64 = 24 * 60 * 60;
    let token = machine_token(&mint_secret());
    let key_hash = sha256_hex(&token);
    let lifetime = worker
        .timeout_minutes
        .map_or(DEFAULT_TTL_SECS, |m| i64::from(m).saturating_mul(60))
        .saturating_add(GRACE_SECS);
    let deadline = chrono::Utc::now() + chrono::Duration::seconds(lifetime);

    let user_id = issuer.user_id;
    let mut tx = state.dispatch_pool().begin().await.map_err(|e| mint_failed(&e))?;
    let (issuer, issuer_key_id) = standing_issuer(&mut tx, issuer, credential).await?;
    let ceiling = cctui_server_kernel::store::acls::user_ceiling(&mut *tx, user_id)
        .await
        .map_err(|e| mint_failed(&e))?;
    let runner_expires_at = match worker.dispatcher_id {
        Some(id) => runner_expiry(&mut tx, id).await.map_err(|e| mint_failed(&e))?,
        None => None,
    };
    let grant = Grant::ephemeral_dispatch(&issuer, runner_expires_at, &ceiling, deadline);
    let preview = cctui_server_kernel::auth::token_preview(&token);
    let label = format!("dispatch session {}", worker.session_id);
    let key_id = cctui_server_kernel::auth::register_key(
        &mut *tx,
        cctui_server_kernel::auth::NewKey {
            user_id,
            key_hash: &key_hash,
            key_preview: Some(&preview),
            label: Some(&label),
            kind: "ephemeral",
            machine_id: Some(worker.machine_id),
            dispatcher_id: None,
            session_id: Some(worker.session_id),
            passkey_id: None,
        },
        grant,
    )
    .await
    .map_err(|e| mint_failed(&e))?;
    if let Some(dispatcher_id) = worker.dispatcher_id {
        cctui_server_kernel::key_authority::bind_worker_key(&mut *tx, key_id, dispatcher_id)
            .await
            .map_err(|e| mint_failed(&e))?;
    }
    if let Some(issuer_key_id) = issuer_key_id {
        cctui_server_kernel::key_authority::bind_worker_issuer(&mut *tx, key_id, issuer_key_id)
            .await
            .map_err(|e| mint_failed(&e))?;
    }
    tx.commit().await.map_err(|e| mint_failed(&e))?;
    tracing::info!(%user_id, machine_id = %worker.machine_id, session_id = %worker.session_id,
        "minted ephemeral dispatch key");
    Ok(token)
}

/// When the key of the enrolled dispatcher running a worker expires.
async fn runner_expiry(
    tx: &mut sqlx::PgConnection,
    dispatcher_id: uuid::Uuid,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT min(k.expires_at) FROM dispatchers d \
         JOIN auth_keys k ON k.key_hash = d.key_hash WHERE d.id = $1",
    )
    .bind(dispatcher_id)
    .fetch_one(&mut *tx)
    .await
}

/// Choose the provider family for a pool election.
///
/// The provider family a pool election is scoped to. Dispatch carries no
/// adapter of its own: the entry's provider hint names the family when there is
/// one, otherwise the forwarded payload's adapter does, defaulting to
/// `claude-code` as the rest of the dispatch path does.
pub fn binding_family(
    hint: Option<&str>,
    payload_adapter: &str,
) -> Result<cctui_server_kernel::accounts_types::Family, (StatusCode, Json<ApiError>)> {
    hint.map(str::trim).filter(|p| !p.is_empty()).map_or_else(
        || {
            cctui_server_kernel::accounts_types::Family::from_adapter(payload_adapter)
                .map_err(|e| bad_request(e.to_string()))
        },
        |p| Ok(cctui_server_kernel::accounts_types::Family::from_provider(p)),
    )
}

/// Map a shared resolver failure onto the dispatch error surface. Callers here
/// are machines: a rejection is a 400 whose detail names every account that was
/// considered and why it was skipped.
fn dispatch_resolve_err(
    e: cctui_server_kernel::accounts_types::ResolveError,
) -> (StatusCode, Json<ApiError>) {
    match e {
        cctui_server_kernel::accounts_types::ResolveError::Rejected(msg) => {
            (StatusCode::BAD_REQUEST, Json(ApiError { error: msg }))
        }
        cctui_server_kernel::accounts_types::ResolveError::Db => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError { error: "could not provision account session".into() }),
        ),
    }
}

/// Choose the explicit account or dispatcher default.
///
/// The account or pool name a dispatch should route through, after applying the
/// fallback precedence: an explicit `req.account` always wins; otherwise the
/// dispatcher's bound default account (if any) is used. The optional provider
/// hint constrains the mint to that provider's family; without one the
/// account's EVERY provider row is minted — the dispatcher default is
/// an identity, so it always mints all providers.
///
/// Pure so the precedence is unit-testable without a DB. `None` means "no
/// account at all" — dispatch then behaves as it did before any account
/// routing existed (no gateway env injected).
#[must_use]
pub fn resolve_dispatch_account(
    explicit_account: Option<&str>,
    explicit_provider: Option<&str>,
    default_account: Option<&str>,
) -> Option<(String, Option<String>)> {
    if let Some(name) = explicit_account.map(str::trim).filter(|a| !a.is_empty()) {
        return Some((
            name.to_string(),
            explicit_provider.map(str::trim).filter(|p| !p.is_empty()).map(str::to_string),
        ));
    }
    default_account.map(|name| (name.to_owned(), None))
}

/// Find duplicate provider families before minting.
///
/// The first provider family that appears twice in the expanded mint set
/// — two same-family provider rows would mint the same env keys
/// (e.g. `ANTHROPIC_AUTH_TOKEN`) and the second mint would silently repoint the
/// session's family token, so the dispatch is rejected instead. Pure
/// for unit-testability.
#[must_use]
pub fn colliding_family(
    families: impl IntoIterator<Item = cctui_server_kernel::accounts_types::Family>,
) -> Option<cctui_server_kernel::accounts_types::Family> {
    let mut seen: Vec<cctui_server_kernel::accounts_types::Family> = Vec::new();
    for f in families {
        if seen.contains(&f) {
            return Some(f);
        }
        seen.push(f);
    }
    None
}

/// Resolve the `(session_id, display_name, dedup_key)` for a dispatch.
///
/// `session_id` is the per-dispatch correlation id the worker registers under
/// and the gateway token binds to. It is ALWAYS a fresh UUID so isolated
/// short-lived pods never chain their logs into one growing conversation.
/// Idempotency rides `dedup_key`, which the dispatcher hashes into the Job name.
/// Claude's daemon derives `short = session_id[..8]` and rejects a dispatch whose
/// `short` isn't `/^[a-f0-9]{8}$/`, so a v4 UUID still satisfies the shape
/// constraint.
///
/// - `None` → fresh UUID, no display name, no dedup (each dispatch is unique).
/// - an already-valid UUID → used as-is (a deliberate retry/resume target) and
///   as its own dedup key, no display name.
/// - any other (human-readable) id → a FRESH UUID session, the original carried
///   as both the display name and the dedup key (so repeat dispatches of the
///   same logical key still coalesce onto one Job while each running round keeps
///   its own isolated session).
#[must_use]
pub fn resolve_dispatch_session_id(
    logical: Option<&str>,
) -> (String, Option<String>, Option<String>) {
    match logical {
        None => (uuid::Uuid::new_v4().to_string(), None, None),
        Some(s) if uuid::Uuid::parse_str(s).is_ok() => (s.to_owned(), None, Some(s.to_owned())),
        Some(s) => (uuid::Uuid::new_v4().to_string(), Some(s.to_owned()), Some(s.to_owned())),
    }
}

/// The dedup key a dispatcher gets for `user_id`'s dispatch.
///
/// Dispatchers derive the worker's name from it, and users can share a
/// dispatcher or its namespace, so a readable key counts only among the
/// dispatches of one user. A UUID names the session itself and stays as given.
fn users_dedup_key(user_id: uuid::Uuid, session_id: &str, key: String) -> String {
    if key == session_id { key } else { format!("{user_id}:{key}") }
}

/// Apply a resolved account model alias to the payload.
///
/// Rewrite `payload.model` to `mapped` iff it differs from `raw`, returning
/// whether a rewrite happened. The dispatch model-alias decision,
/// factored out of the async per-account resolution loop so it's unit-testable
/// without a DB: an unchanged mapping (an alias miss, since `resolve_account_model`
/// fails soft to its input) is a no-op that leaves `model` — and every other
/// key, e.g. `effort` — verbatim.
#[must_use]
pub fn rewrite_model_if_aliased(payload: &mut serde_json::Value, raw: &str, mapped: &str) -> bool {
    if mapped == raw {
        return false;
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".into(), serde_json::Value::String(mapped.to_owned()));
        return true;
    }
    false
}

/// What a dispatcher routes an account-less dispatch through.
#[derive(Debug, PartialEq, Eq)]
pub enum DefaultBinding {
    /// One account identity, by the *name* `mint` resolution consumes —
    /// default injection mints ALL of that identity's providers, so no
    /// provider hint travels with it.
    Account(String),
    /// A pool, by id: elected per dispatch, and no account name can shadow it.
    Pool(uuid::Uuid),
}

/// An account binding is the more specific instruction, so it wins when a
/// dispatcher carries both. Pure so the precedence is unit-testable.
#[must_use]
pub fn default_binding(
    account: Option<String>,
    pool_id: Option<uuid::Uuid>,
) -> Option<DefaultBinding> {
    account.map(DefaultBinding::Account).or_else(|| pool_id.map(DefaultBinding::Pool))
}

/// The identity a dispatcher is bound to for dispatches that name no account.
///
/// `None` when the row carries neither binding, or when the one it carries
/// points at a deleted row (the `ON DELETE SET NULL` FKs clear it). A DB error
/// degrades to `None` so a lookup hiccup never blocks an otherwise-valid
/// dispatch.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(dispatcher = dispatcher_name, user_id = %user_id)
)]
async fn dispatcher_default_binding(
    state: &impl DispatchContext,
    dispatcher_name: &str,
    user_id: uuid::Uuid,
) -> Option<DefaultBinding> {
    let row: Option<(Option<String>, Option<uuid::Uuid>)> = sqlx::query_as(
        "SELECT a.name, d.default_pool_id \
         FROM dispatchers d \
         LEFT JOIN accounts a ON a.id = d.default_account_id \
         WHERE d.name = $1 AND d.user_id = $2 \
           AND d.deleted_at IS NULL AND d.revoked_at IS NULL \
         ORDER BY d.created_at LIMIT 1",
    )
    .bind(dispatcher_name)
    .bind(user_id)
    .fetch_optional(state.dispatch_pool())
    .await
    .ok()
    .flatten();
    row.and_then(|(account, pool_id)| default_binding(account, pool_id))
}

/// Resolve an authorized enrolled or configured dispatcher.
///
/// Resolve a dispatcher *name* for the caller: an enrolled dispatcher
/// takes precedence, falling back to the global env-configured http registry.
///
/// Returns `Ok(None)` to mean "no such name anywhere" so the caller can 404
/// distinctly from a permission denial. An enrolled dispatcher resolves to an
/// [`EnrolledDispatcher`] that sends Dispatch commands over the WS hub.
///
/// Ownership scoping mirrors machines & connectors: a user token sees
/// only its own enrolled dispatchers (`user_id = caller`); the admin token
/// (`user_id` is `None` — the only authenticated role without a user) gets the
/// same god-view it has elsewhere and resolves by name across ALL owners. Names
/// are unique per `(user_id, name)` but not globally, so the admin path takes a
/// deterministic `ORDER BY created_at LIMIT 1` — acceptable until dispatchers
/// are addressable by id; if two users enroll the same name, admin hits the
/// oldest.
///
/// A user whose dispatch policy names `name` resolves it across owners too:
/// that is how a service identity reaches a dispatcher another user enrolled.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = ?user_id, dispatcher = name))]
pub async fn resolve_dispatcher(
    state: &impl DispatchContext,
    user_id: Option<uuid::Uuid>,
    name: &str,
) -> Result<Option<std::sync::Arc<dyn Dispatcher>>, DispatchError> {
    Ok(resolve_target(state, user_id, name).await?.map(|t| t.dispatcher))
}

/// A resolved dispatcher, with its enrolled form when it has one.
struct Target {
    dispatcher: std::sync::Arc<dyn Dispatcher>,
    enrolled: Option<std::sync::Arc<EnrolledDispatcher>>,
    owner: Option<uuid::Uuid>,
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = ?user_id, dispatcher = name))]
async fn resolve_target(
    state: &impl DispatchContext,
    user_id: Option<uuid::Uuid>,
    name: &str,
) -> Result<Option<Target>, DispatchError> {
    let owner_filter = match user_id {
        Some(uid) => {
            let granted = crate::store::dispatch_policies::grants_dispatcher(
                state.dispatch_pool(),
                uid,
                name,
            )
            .await
            .map_err(|e| DispatchError::Backend(format!("dispatch policy lookup: {e}")))?;
            if granted { None } else { Some(uid) }
        }
        None => None,
    };
    let row: Option<(uuid::Uuid, bool, Option<uuid::Uuid>)> = sqlx::query_as(
        "SELECT id, $3 = ANY(features), user_id FROM dispatchers \
         WHERE ($1::uuid IS NULL OR user_id = $1) AND name = $2 \
         AND deleted_at IS NULL AND revoked_at IS NULL \
         ORDER BY created_at LIMIT 1",
    )
    .bind(owner_filter)
    .bind(name)
    .bind(cctui_proto::ws::DISPATCHER_FEATURE_DEDUP_CHECK)
    .fetch_optional(state.dispatch_pool())
    .await
    .map_err(|e| DispatchError::Backend(format!("dispatcher lookup: {e}")))?;
    if let Some((dispatcher_id, dedup_check, owner)) = row {
        let enrolled = std::sync::Arc::new(
            EnrolledDispatcher::new(name, dispatcher_id, state.dispatch_bus().clone())
                .with_dedup_check(dedup_check)
                .with_hold(state.dispatchers().hold()),
        );
        return Ok(Some(Target { dispatcher: enrolled.clone(), enrolled: Some(enrolled), owner }));
    }
    // Fall back to a global env-configured http dispatcher (escape hatch).
    match state.dispatchers().get(name) {
        Ok(dispatcher) => Ok(Some(Target { dispatcher, enrolled: None, owner: None })),
        Err(DispatchError::UnknownDispatcher(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

pub use cctui_server_kernel::dispatch_types::{DispatchResult, Forwarded};

/// A dispatch that passed every pre-flight check: the dispatcher it targets,
/// the session identity it will run under, and the payload to forward (with the
/// display name carried over, no credentials injected yet).
struct ValidatedDispatch {
    dispatcher: std::sync::Arc<dyn Dispatcher>,
    enrolled: Option<std::sync::Arc<EnrolledDispatcher>>,
    session_id: String,
    dedup_key: Option<String>,
    caller: String,
    forwarded_payload: serde_json::Value,
}

/// The gateway routing a dispatch resolved to: the provider rows to mint
/// session tokens for and the pool (if any) the session is stamped with.
struct AccountRouting {
    mints: Vec<ProviderRow>,
    bound_pool: Option<uuid::Uuid>,
}

fn provision_err() -> (StatusCode, Json<ApiError>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiError { error: "could not provision account session".into() }),
    )
}

/// Resolve the dispatcher, mint the session identity, alert that a dispatch
/// arrived, then run the caller/payload checks.
#[tracing::instrument(target = "otel", skip_all)]
async fn validate_dispatch(
    state: &impl DispatchContext,
    ctx: &AuthContext,
    req: &DispatchRequest,
    granted_identities: &[String],
) -> DispatchResult<ValidatedDispatch> {
    let resolved = resolve_target(state, ctx.owner_filter(), &req.dispatcher).await;
    let Target { dispatcher, enrolled, owner } = match resolved {
        Ok(Some(t)) => t,
        Ok(None) => {
            let known = state.dispatchers().ids().join(", ");
            tracing::warn!(
                "dispatch rejected: unknown dispatcher {} (known: {known})",
                req.dispatcher
            );
            return Err((
                StatusCode::NOT_FOUND,
                Json(ApiError {
                    error: format!("unknown dispatcher: {}. known: [{known}]", req.dispatcher),
                }),
            ));
        }
        Err(e) => {
            tracing::error!("dispatcher resolution failed: {e}");
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(ApiError { error: format!("dispatcher unavailable: {e}") }),
            ));
        }
    };

    // Cross-replica delivery: if a live PEER replica holds this
    // dispatcher's WS, the bus's peer transport forwards the Dispatch frame to
    // it inside `EnrolledDispatcher::dispatch` — side effects (ntfy, ephemeral
    // key mint, webhook registration) run here exactly once either way.

    // Claude's daemon derives `short = session_id[..8]` and rejects a dispatch
    // unless `short` matches /^[a-f0-9]{8}$/ — so the worker's session id must be
    // UUID-shaped. A non-UUID logical id becomes the display name and
    // `dedup_key` (hashed into the Job name, so duplicate webhooks coalesce)
    // while each round gets a fresh UUID session.
    let (session_id, display_name, dedup_key) =
        resolve_dispatch_session_id(req.session_id.as_deref());
    let dedup_key = dedup_key.map(|key| users_dedup_key(ctx.user_id, &session_id, key));

    // Alert that a dispatch arrived. Built from the *original* payload
    // (before the machine key is injected) and no-ops unless ntfy is configured.
    let caller = caller_label(state, ctx.owner_filter()).await;
    let summary = summarize(&req.payload);
    state.notify(DispatchNotification {
        event: DispatchEvent::Received,
        session_id: session_id.clone(),
        title: format!("Dispatch received → {}", req.dispatcher),
        message: format!("user: {caller}\nsession: {session_id}\n{summary}"),
        owner: None,
        registered: false,
    });

    // We do NOT pre-create a session row: the worker's cctui-daemon
    // self-dispatches the real session on boot and registers it
    // directly under the shared `dispatch` machine — forcing this pre-minted
    // (UUID-shaped) `session_id` so the registered id matches the id
    // the gateway token is bound to. A pre-minted row would just linger as an
    // empty `dispatch:<origin>` placeholder alongside it. Double dispatch is
    // still idempotent: the dispatcher derives the k8s Job name from
    // `sha(dedup_key)` (the caller and their logical key), so a repeat of the
    // same key maps to the same Job (409 → same handle) even though each
    // dispatch mints a fresh `session_id`.

    // Dispatch permission is the `dispatch` scope, enforced uniformly for every
    // caller. Admin holds the scope by ceiling.
    ctx.requires(cctui_server_kernel::auth::Scope::Dispatch).map_err(|s| {
        tracing::warn!(uid = %ctx.user_id, "dispatch denied: caller lacks dispatch scope");
        (s, Json(ApiError { error: "dispatch is not permitted for this token".into() }))
    })?;

    if let Some(uid) = ctx.owner_filter()
        && dedup_key.as_deref() == Some(session_id.as_str())
    {
        refuse_foreign_session(state.dispatch_pool(), uid, &session_id).await?;
    }

    // Gated on `dispatching_user` to match webhook registration: the env admin
    // token has no owning user and never registers a webhook.
    if let (Some(_), Some(notify_url)) =
        (dispatching_user(ctx), req.notify_url.as_deref().filter(|u| !u.trim().is_empty()))
    {
        crate::webhook::validate_notify_url(notify_url).await.map_err(|e| {
            tracing::warn!(uid = %ctx.user_id, "dispatch rejected: unsafe notify_url ({e})");
            (StatusCode::BAD_REQUEST, Json(ApiError { error: format!("invalid notify_url: {e}") }))
        })?;
    }

    crate::dispatch_policy::check_identity(
        ctx.owner_filter(),
        owner,
        granted_identities,
        &req.payload,
    )
    .map_err(|(status, v)| {
        tracing::warn!(uid = %ctx.user_id, dispatcher = %req.dispatcher, "dispatch refused: {v}");
        (status, Json(ApiError { error: v.to_string() }))
    })?;

    cctui_proto::worker_env::check_caller_payload_env(&req.payload).map_err(|e| {
        tracing::warn!(uid = %ctx.user_id, "dispatch rejected: {e}");
        (StatusCode::BAD_REQUEST, Json(ApiError { error: e }))
    })?;

    let mut forwarded_payload = req.payload.clone();
    if let Some(obj) = forwarded_payload.as_object_mut() {
        obj.remove(cctui_proto::worker_env::SERVER_ENV_KEYS_FIELD);
    }
    // Carry the caller's logical id as the session display name (the session id
    // itself is a derived UUID) so the UI still shows e.g.
    // `triage-PROJ-2026…`. Only when the caller didn't already name the session.
    if let Some(name) = &display_name
        && let Some(obj) = forwarded_payload.as_object_mut()
    {
        obj.entry("name").or_insert_with(|| serde_json::Value::String(name.clone()));
    }

    Ok(ValidatedDispatch { dispatcher, enrolled, session_id, dedup_key, caller, forwarded_payload })
}

/// Refuse a dispatch that names a session of another user, or of nobody: that
/// one is the env admin token's.
///
/// The callback, the spawn ceiling, the hook record and the workload handle
/// are all keyed by the session id, so the dispatch would overwrite theirs.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %uid, session_id = session_id))]
async fn refuse_foreign_session(
    pool: &sqlx::PgPool,
    uid: uuid::Uuid,
    session_id: &str,
) -> DispatchResult<()> {
    let foreign: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
                         WHERE s.id = $1 \
                           AND COALESCE(s.user_id, m.user_id) IS DISTINCT FROM $2) \
             OR EXISTS (SELECT 1 FROM dispatch_records \
                         WHERE session_id = $1 AND user_id IS DISTINCT FROM $2 \
                           AND outcome IN ('pending', 'forwarded')) \
             OR EXISTS (SELECT 1 FROM session_webhooks \
                         WHERE session_id = $1 AND user_id IS DISTINCT FROM $2)",
    )
    .bind(session_id)
    .bind(uid)
    .fetch_one(pool)
    .await
    .map_err(|e| {
        tracing::error!(%session_id, error = %e, "session owner lookup failed");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError { error: "could not check who owns the named session".into() }),
        )
    })?;
    if foreign {
        tracing::warn!(%uid, %session_id, "dispatch refused: the session belongs to another user");
        return Err((
            StatusCode::CONFLICT,
            Json(ApiError {
                error: format!("session_id {session_id} is in use by another user; name a new one"),
            }),
        ));
    }
    Ok(())
}

/// Resolve the caller's stable dispatch machine and forward a per-session
/// ephemeral key for it to the pod via a reserved payload key. The dispatcher
/// lifts it into `CCTUI_MACHINE_KEY` and keeps it OUT of `TASK_PAYLOAD_JSON`, so
/// the worker's daemon runs AS this one machine without a per-pod enroll. The
/// shared `dispatch` machine still groups every dispatched session under one
/// logical machine, but a leaked worker key only impersonates its own session
/// and expires with it.
#[tracing::instrument(target = "otel", skip_all)]
async fn inject_worker_credential(
    state: &impl DispatchContext,
    caller: &AuthContext,
    credential: Credential<'_>,
    session_id: &str,
    (timeout_minutes, dispatcher_id): (Option<u32>, Option<uuid::Uuid>),
    forwarded_payload: &mut serde_json::Value,
) -> DispatchResult<()> {
    let machine_id = ensure_dispatch_machine(state, caller.user_id).await.map_err(|e| {
        tracing::error!("ensure_dispatch_machine failed: {e}");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError { error: "could not resolve dispatch machine".into() }),
        )
    })?;
    let worker = WorkerKey { machine_id, session_id, timeout_minutes, dispatcher_id };
    let key = mint_ephemeral_dispatch_key(state, caller, credential, &worker).await?;
    if let Some(obj) = forwarded_payload.as_object_mut() {
        obj.insert("cctui_machine_key".into(), serde_json::Value::String(key));
    }
    Ok(())
}

type RoutedAccounts = (Vec<(String, Option<String>)>, Option<uuid::Uuid>);

/// The `(account name or id, provider hint)` pairs a dispatch routes through, every pool
/// name already elected to a member, plus the pool that owns the session's
/// failover boundary. An explicit `req.accounts` list wins — it's the
/// cross-account mix form, each entry optionally family-constrained by its
/// provider hint. Otherwise the singular `req.account` (or the dispatcher's
/// bound default identity) is used. A bare account name mints EVERY provider
/// the identity carries. With no account either way, nothing is returned.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %uid))]
async fn resolve_routed_accounts(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    uid: uuid::Uuid,
    requested_model: Option<&str>,
    payload_adapter: &str,
) -> DispatchResult<RoutedAccounts> {
    let mut bound_pool: Option<uuid::Uuid> = None;
    let accounts: Vec<(String, Option<String>)> = if !req.accounts.is_empty() {
        req.accounts.iter().map(|a| (a.account.clone(), a.provider.clone())).collect()
    } else if let Some(explicit) =
        resolve_dispatch_account(req.account.as_deref(), req.provider.as_deref(), None)
    {
        vec![explicit]
    } else {
        // Nothing named: the dispatcher's own binding decides. A bound pool
        // elects here, per dispatch — the whole point of binding one.
        match dispatcher_default_binding(state, &req.dispatcher, uid).await {
            Some(DefaultBinding::Account(name)) => vec![(name, None)],
            Some(DefaultBinding::Pool(pool_id)) => {
                let (account, pool_id) =
                    crate::hooks::DispatchAccountResolution::resolve_pool_by_id(
                        state,
                        uid,
                        binding_family(None, payload_adapter)?,
                        requested_model,
                        pool_id,
                    )
                    .await
                    .map_err(dispatch_resolve_err)?;
                bound_pool = Some(pool_id);
                vec![(account.key(), None)]
            }
            None => Vec::new(),
        }
    };

    // Every name accepted here may be a pool: elect a member now, by the
    // pool's own strategy, and keep the pool so the minted token can be
    // stamped with it. An account of the caller's answering to the same
    // name always wins.
    let mut resolved: Vec<(String, Option<String>)> = Vec::with_capacity(accounts.len());
    for (name, hint) in accounts {
        let family = binding_family(hint.as_deref(), payload_adapter)?;
        let bound = crate::hooks::DispatchAccountResolution::resolve_account_or_pool(
            state,
            uid,
            family,
            requested_model,
            &name,
        )
        .await
        .map_err(dispatch_resolve_err)?;
        if bound.pool_id.is_some() {
            // One column, one pool: the first pool named owns the session's
            // failover boundary. A second pool in the same cross-family list
            // still elects, it just cannot also claim the stamp.
            bound_pool = bound_pool.or(bound.pool_id);
        }
        resolved.push((bound.account.key(), hint));
    }
    Ok((resolved, bound_pool))
}

/// Map `payload.model` through the resolved account(s) aliases, mirroring the
/// spawn path. Fails soft: a non-alias model or an unresolved account passes
/// through untouched; `effort` is never touched.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %uid))]
async fn apply_model_aliases(
    state: &impl DispatchContext,
    uid: uuid::Uuid,
    accounts: &[(String, Option<String>)],
    forwarded_payload: &mut serde_json::Value,
) {
    let Some(raw_model) = forwarded_payload
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return;
    };
    for (account_name, hint) in accounts {
        let Ok(Some(rows)) =
            crate::hooks::DispatchMint::account_provider_rows(state, uid, account_name).await
        else {
            continue;
        };
        let hint = hint.as_deref().map(str::trim).filter(|p| !p.is_empty());
        let mut candidates = Vec::new();
        for row in alias_rows(&rows, hint) {
            let flipped = crate::hooks::DispatchMint::flip_model_redirect(
                state,
                uid,
                row.id,
                row.family(),
                &raw_model,
            )
            .await;
            candidates.push((row, flipped));
        }
        let mapped = pick_model_alias(&candidates, hint.is_some(), &raw_model);
        if rewrite_model_if_aliased(forwarded_payload, &raw_model, &mapped) {
            return;
        }
    }
}

/// The provider rows a dispatch resolves aliases against, in priority order:
/// the hinted family's row only, else one row per family, Anthropic first.
#[must_use]
pub fn alias_rows<'a>(rows: &'a [ProviderRow], hint: Option<&str>) -> Vec<&'a ProviderRow> {
    use cctui_server_kernel::accounts_types::Family;
    let families = hint.map_or_else(
        || vec![Family::Anthropic, Family::Openai, Family::Fireworks, Family::Google],
        |p| vec![Family::from_provider(p)],
    );
    families.into_iter().filter_map(|f| rows.iter().find(|r| r.family() == f)).collect()
}

/// The first rewrite among `(row, redirect-flipped model)` candidates, else `raw`.
///
/// Only a hinted dispatch takes a catalog's first-entry fallback, as a spawn
/// would; a bare dispatch must not let a catalog capture names it does not list.
#[must_use]
pub fn pick_model_alias(candidates: &[(&ProviderRow, String)], hinted: bool, raw: &str) -> String {
    candidates
        .iter()
        .map(|(row, model)| {
            cctui_server_kernel::accounts_types::resolve_row_model(row, model, hinted)
        })
        .find(|mapped| mapped != raw)
        .unwrap_or_else(|| raw.to_owned())
}

/// Expand each named account into the provider rows to mint: the hinted
/// family's row only, or every row for a bare name. Two same-family rows would
/// mint the same env keys (e.g. `ANTHROPIC_AUTH_TOKEN`) and silently repoint the
/// session's family token; reject rather than clobber.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %uid))]
async fn expand_provider_rows(
    state: &impl DispatchContext,
    uid: uuid::Uuid,
    accounts: Vec<(String, Option<String>)>,
) -> DispatchResult<Vec<ProviderRow>> {
    let mut mints: Vec<ProviderRow> = Vec::new();
    for (account_name, provider_hint) in accounts {
        let rows = match crate::hooks::DispatchMint::account_provider_rows(
            state,
            uid,
            &account_name,
        )
        .await
        {
            Ok(Some(rows)) if !rows.is_empty() => rows,
            Ok(_) => {
                return Err((
                    StatusCode::NOT_FOUND,
                    Json(ApiError {
                        error: format!(
                            "no account named {account_name:?} with a connected provider"
                        ),
                    }),
                ));
            }
            Err(e) => {
                tracing::error!("resolving dispatch account {account_name:?}: {e}");
                return Err(provision_err());
            }
        };
        match provider_hint.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
            Some(p) => {
                let family = cctui_server_kernel::accounts_types::Family::from_provider(p);
                let before = mints.len();
                mints.extend(rows.into_iter().filter(|r| r.family() == family));
                if mints.len() == before {
                    return Err((
                        StatusCode::NOT_FOUND,
                        Json(ApiError {
                            error: format!(
                                "account {account_name:?} has no {} provider",
                                family.label()
                            ),
                        }),
                    ));
                }
            }
            None => mints.extend(rows),
        }
    }

    if let Some(family) = colliding_family(mints.iter().map(ProviderRow::family)) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: format!(
                    "multiple dispatch accounts resolve to the {} provider family; \
                     specify at most one account per family",
                    family.label()
                ),
            }),
        ));
    }
    Ok(mints)
}

/// Mint a session-scoped gateway token per provider row and merge the gateway
/// base-url + token env into `payload.env` so the worker pod routes through
/// the passthrough gateway.
#[tracing::instrument(target = "otel", skip_all)]
async fn mint_gateway_env(
    state: &impl DispatchContext,
    mints: Vec<ProviderRow>,
    session_id: &str,
    forwarded_payload: &mut serde_json::Value,
) -> DispatchResult<()> {
    for row in mints {
        match crate::hooks::DispatchMint::mint_session_env_for_account(state, row.id, session_id)
            .await
        {
            Ok(Some(gateway_env)) => {
                let dropped = merge_server_env(forwarded_payload, gateway_env);
                if !dropped.is_empty() {
                    tracing::warn!(
                        %session_id,
                        provider_id = %row.id,
                        dropped = %dropped.join(","),
                        "account env names a worker reserves left out of the dispatch"
                    );
                }
            }
            Ok(None) => {
                tracing::error!(
                    provider_id = %row.id,
                    "mint_session_env_for_account (dispatch): provider row vanished mid-dispatch"
                );
                return Err(provision_err());
            }
            Err(e) => {
                tracing::error!(provider_id = %row.id, "mint_session_env_for_account (dispatch) failed: {e}");
                return Err(provision_err());
            }
        }
    }
    Ok(())
}

/// Merge server-minted env into `payload.env` and name its keys in
/// `server_env_keys` so dispatchers exempt them from the reserved-name check.
///
/// An account's env may hold names meant for its machines that would steer a
/// worker's root phases: those are left out, and returned.
pub fn merge_server_env(
    payload: &mut serde_json::Value,
    mut minted: std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    use cctui_proto::worker_env::{SERVER_ENV_KEYS_FIELD, is_operator_only};
    let dropped: Vec<String> = minted.keys().filter(|k| is_operator_only(k)).cloned().collect();
    minted.retain(|k, _| !is_operator_only(k));
    let Some(obj) = payload.as_object_mut() else { return dropped };
    let keys: Vec<serde_json::Value> =
        minted.keys().map(|k| serde_json::Value::String(k.clone())).collect();
    if let Some(env_obj) = obj
        .entry("env")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
        .as_object_mut()
    {
        for (k, v) in minted {
            env_obj.insert(k, serde_json::Value::String(v));
        }
    }
    if let Some(list) = obj
        .entry(SERVER_ENV_KEYS_FIELD)
        .or_insert_with(|| serde_json::Value::Array(Vec::new()))
        .as_array_mut()
    {
        for k in keys {
            if !list.contains(&k) {
                list.push(k);
            }
        }
    }
    dropped
}

/// Account-scoped routing on the dispatch path: resolve which accounts the
/// dispatch runs through, map the model through their aliases, and expand them
/// into the provider rows to mint.
#[tracing::instrument(target = "otel", skip_all)]
async fn resolve_account_routing(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    uid: uuid::Uuid,
    forwarded_payload: &mut serde_json::Value,
) -> DispatchResult<AccountRouting> {
    let requested_model = req
        .payload
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let payload_adapter = payload_adapter(&req.payload).unwrap_or("claude-code").to_owned();
    let (accounts, bound_pool) =
        resolve_routed_accounts(state, req, uid, requested_model.as_deref(), &payload_adapter)
            .await?;
    apply_model_aliases(state, uid, &accounts, forwarded_payload).await;
    let mints = expand_provider_rows(state, uid, accounts).await?;
    Ok(AccountRouting { mints, bound_pool })
}

/// Write the worker's effective hook policy into its payload and record it.
#[tracing::instrument(target = "otel", skip_all)]
async fn attach_hook_policy(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    session_id: &str,
    forwarded_payload: &mut serde_json::Value,
) -> DispatchResult<()> {
    let adapter = payload_adapter(&req.payload).unwrap_or("claude-code");
    crate::hooks::DispatchAccountStore::for_dispatch(state, session_id, adapter, forwarded_payload)
        .await
        .map_err(|e| match e {
            cctui_server_kernel::accounts_types::PolicyError::Rejected(reason) => {
                bad_request(reason)
            }
            cctui_server_kernel::accounts_types::PolicyError::Db(error) => {
                tracing::error!(session = %session_id, %error, "hook policy record failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ApiError { error: "could not record the worker's hook policy".into() }),
                )
            }
        })
}

/// Persist the worker child-spawn ceiling before forwarding.
///
/// `payload.spawn_capability` declares what the dispatched worker may spawn
/// through `CctuiAgent`. It is read here, server-side, and never forwarded —
/// the worker must not be able to read or restate its own capability. A
/// policy-bound worker may spawn no children: they would escape the policy,
/// so its dispatch is refused when that ceiling cannot be persisted.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn persist_spawn_capability(
    state: &impl DispatchContext,
    session_id: &str,
    forwarded_payload: &mut serde_json::Value,
    policy_bound: bool,
) -> DispatchResult<()> {
    let declared = forwarded_payload
        .as_object_mut()
        .and_then(|obj| obj.remove("spawn_capability"))
        .and_then(|raw| serde_json::from_value::<cctui_proto::api::SpawnCapability>(raw).ok())
        .filter(|cap| !cap.is_empty());
    let mut cap = match declared {
        Some(cap) => cap,
        None => state.spawn_default_capability().await,
    };
    if cap.max_permission_mode.is_none() {
        cap.max_permission_mode = Some(dispatch_ceiling(forwarded_payload));
    }
    if let Some(mode) = named_mode(forwarded_payload)
        && let Err(e) = chosen_mode::keep(state.dispatch_pool(), session_id, mode).await
    {
        tracing::error!(session = %session_id, error = %e, "the worker's chosen mode was not kept");
    }
    if policy_bound {
        cap.max_children = Some(0);
    }
    if let Err(e) = spawn_capabilities::upsert(state.dispatch_pool(), session_id, &cap).await {
        tracing::error!(
            session = %session_id,
            error = %e,
            "spawn-capability persist failed — CctuiAgent will be lost on server restart"
        );
        if policy_bound {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError { error: "could not record the worker's spawn capability".into() }),
            ));
        }
    }
    state.cache_spawn_capability(session_id, cap);
    Ok(())
}

/// Derive the child permission ceiling from the worker mode.
///
/// Child posture ceiling when the dispatcher names none: the worker's own
/// mode. Dispatched workers run approvals-off (the pod is the sandbox), so this
/// is `Yolo` unless `payload.permission_mode` says otherwise.
///
/// By design: a yolo parent may spawn yolo children. `spawn_child` still clamps
/// to the parent's reported mode, so a child never outranks its parent. Callers
/// that want a stricter tree set `spawn_capability.max_permission_mode`.
#[must_use]
pub fn dispatch_ceiling(payload: &serde_json::Value) -> cctui_proto::adapter::PermissionMode {
    named_mode(payload).unwrap_or(cctui_proto::adapter::PermissionMode::Yolo)
}

fn named_mode(payload: &serde_json::Value) -> Option<cctui_proto::adapter::PermissionMode> {
    payload
        .get("permission_mode")
        .and_then(serde_json::Value::as_str)
        .and_then(cctui_proto::adapter::PermissionMode::from_session_label)
}

/// Forward the prepared dispatch, persist the returned handle and map a
/// placement failure onto the error surface.
///
/// The dispatch is tracked as pending under its request id until its reply
/// confirms or refuses it; an unconfirmed one stays pending for
/// [`reconcile_unconfirmed`].
#[tracing::instrument(target = "otel", skip_all)]
async fn forward_dispatch(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    v: &ValidatedDispatch,
) -> DispatchResult<(StatusCode, Json<DispatchResponse>)> {
    let ValidatedDispatch { dispatcher, session_id, dedup_key, caller, forwarded_payload, .. } = v;
    let origin = dispatcher.id();
    let pool = state.dispatch_pool();
    let spec = DispatchSpec {
        session_id,
        timeout_minutes: req.timeout,
        reply_url: req.reply_url.as_deref(),
        dedup_key: dedup_key.as_deref(),
        payload: forwarded_payload,
    };
    let request_id = uuid::Uuid::new_v4();
    let pending = Pending {
        request_id,
        session_id,
        dispatcher_name: origin,
        dispatcher_id: v.enrolled.as_ref().map(|e| e.dispatcher_id()),
        dedup_key: dedup_key.as_deref(),
    };
    if let Err(e) = track_pending(pool, &pending).await {
        tracing::warn!(%session_id, "failed to track the pending dispatch: {e}");
    }

    let sent = dispatcher
        .dispatch_tracked(&spec, request_id)
        .instrument(step("dispatcher_round_trip"))
        .await;
    if !matches!(sent, Err(DispatchError::Unconfirmed(_)))
        && let Err(e) = clear_pending(pool, request_id).await
    {
        tracing::warn!(%session_id, "failed to clear the pending dispatch: {e}");
    }
    let handle = match sent {
        Ok(h) => {
            notify_forwarded(state, req, v, &h);
            // Best-effort: a failure here must never block an otherwise-valid dispatch.
            if let Err(e) =
                persist_handle(pool, session_id, origin, &h.handle, h.namespace.as_deref()).await
            {
                tracing::warn!(%session_id, "failed to persist dispatch handle: {e}");
            }
            h
        }
        Err(e @ DispatchError::Unconfirmed(_)) => {
            tracing::error!(
                dispatcher = %req.dispatcher,
                session = %session_id,
                error = %e,
                "dispatch outcome unknown — the dispatcher took it and may still start the \
                 worker; its late reply settles it, and a retry with the same session id \
                 joins that run"
            );
            state.notify(DispatchNotification {
                event: DispatchEvent::Failed,
                session_id: session_id.clone(),
                title: format!("Dispatch UNCONFIRMED → {}", req.dispatcher),
                message: format!("user: {caller}\nsession: {session_id}\nerror: {e}"),
                owner: None,
                registered: false,
            });
            return Err(unconfirmed(req.session_id.as_deref().unwrap_or(session_id), &e));
        }
        Err(e) => return Err(not_placed(state, req, v, &e)),
    };

    Ok(accepted(v, handle))
}

fn not_placed(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    v: &ValidatedDispatch,
    e: &DispatchError,
) -> (StatusCode, Json<ApiError>) {
    let (session_id, caller) = (&v.session_id, &v.caller);
    tracing::error!(
        dispatcher = %req.dispatcher,
        session = %session_id,
        error = %e,
        "dispatch not placed — no worker exists for this session; any claim the \
         caller took (tag/assignee) is now stale"
    );
    state.notify(DispatchNotification {
        event: DispatchEvent::Failed,
        session_id: session_id.clone(),
        title: format!("Dispatch FAILED → {}", req.dispatcher),
        message: format!("user: {caller}\nsession: {session_id}\nerror: {e}"),
        owner: None,
        registered: false,
    });
    let code = match e {
        DispatchError::InvalidIntent(_) => StatusCode::BAD_REQUEST,
        DispatchError::UnknownDispatcher(_) => StatusCode::NOT_FOUND,
        DispatchError::Backend(_) => StatusCode::BAD_GATEWAY,
        DispatchError::Unsupported(_) => StatusCode::NOT_IMPLEMENTED,
        DispatchError::Unconfirmed(_) => StatusCode::GATEWAY_TIMEOUT,
    };
    (code, Json(ApiError { error: e.to_string() }))
}

/// Persist the opaque handle so the completion-webhook sweep can ask this
/// dispatcher whether the workload later died without a conclusion.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, dispatcher = dispatcher_name)
)]
async fn persist_handle(
    exec: impl sqlx::PgExecutor<'_>,
    session_id: &str,
    dispatcher_name: &str,
    handle: &str,
    namespace: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO dispatch_handles (session_id, dispatcher_name, handle, namespace) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (session_id) DO UPDATE SET \
           dispatcher_name = EXCLUDED.dispatcher_name, \
           handle = EXCLUDED.handle, \
           namespace = EXCLUDED.namespace, \
           created_at = now(), \
           gone_at = NULL",
    )
    .bind(session_id)
    .bind(dispatcher_name)
    .bind(handle)
    .bind(namespace)
    .execute(exec)
    .await
    .map(drop)
}

/// A dispatch about to be sent to a dispatcher under `request_id`.
pub struct Pending<'a> {
    pub request_id: uuid::Uuid,
    pub session_id: &'a str,
    pub dispatcher_name: &'a str,
    /// The enrolled dispatcher it is sent to; `None` for an HTTP dispatcher.
    pub dispatcher_id: Option<uuid::Uuid>,
    pub dedup_key: Option<&'a str>,
}

/// Record a dispatch about to be sent. One never answered is settled by
/// [`crate::unanswered::sweep`].
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %p.session_id, request_id = %p.request_id)
)]
pub async fn track_pending(
    exec: impl sqlx::PgExecutor<'_>,
    p: &Pending<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO dispatch_pending \
           (request_id, session_id, dispatcher_name, dispatcher_id, dedup_key) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(p.request_id)
    .bind(p.session_id)
    .bind(p.dispatcher_name)
    .bind(p.dispatcher_id)
    .bind(p.dedup_key)
    .execute(exec)
    .await
    .map(drop)
}

#[tracing::instrument(target = "otel", skip_all, fields(request_id = %request_id))]
async fn clear_pending(
    exec: impl sqlx::PgExecutor<'_>,
    request_id: uuid::Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM dispatch_pending WHERE request_id = $1")
        .bind(request_id)
        .execute(exec)
        .await
        .map(drop)
}

/// What a dispatch reply no caller was waiting for did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconciled {
    /// No pending dispatch has its request id: it was already settled.
    Unknown,
    /// The pending dispatch was sent to another dispatcher or session; it is
    /// left pending.
    Foreign,
    /// The worker was placed after all, by the dispatcher named here.
    Forwarded {
        dispatcher: String,
    },
    Refused,
}

/// Settle a pending dispatch from a reply that arrived after its caller gave
/// up, late on the same connection or replayed after a reconnect.
///
/// Only `dispatcher_id`, the dispatcher the dispatch was sent to, may settle
/// it. The pending row is claimed atomically, so a reply settles it at most
/// once, and nothing is ever sent again: the worker the reply names is the
/// only one.
#[tracing::instrument(target = "otel", skip_all, fields(dispatcher_id = %dispatcher_id))]
pub async fn reconcile_unconfirmed(
    pool: &sqlx::PgPool,
    dispatcher_id: uuid::Uuid,
    reply: &cctui_proto::ws::DispatcherFrameUp,
) -> Result<Reconciled, sqlx::Error> {
    use crate::store::dispatch_records as records;
    let cctui_proto::ws::DispatcherFrameUp::DispatchResult {
        request_id,
        session_id: sid,
        handle,
        namespace,
        status,
        exposure,
        error,
        ..
    } = reply
    else {
        return Ok(Reconciled::Unknown);
    };
    let mut tx = pool.begin().await?;
    let row: Option<(String, Option<uuid::Uuid>, String, Option<String>)> = sqlx::query_as(
        "SELECT session_id, dispatcher_id, dispatcher_name, dedup_key FROM dispatch_pending \
         WHERE request_id = $1 FOR UPDATE",
    )
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((pending_sid, sent_to, dispatcher_name, dedup_key)) = row else {
        return Ok(Reconciled::Unknown);
    };
    if pending_sid != *sid || sent_to != Some(dispatcher_id) {
        return Ok(Reconciled::Foreign);
    }
    sqlx::query("DELETE FROM dispatch_pending WHERE request_id = $1")
        .bind(request_id)
        .execute(&mut *tx)
        .await?;
    let status = status.as_deref().unwrap_or("dispatched");
    let refused = error.as_deref();
    if refused.is_none() {
        persist_handle(&mut *tx, sid, &dispatcher_name, handle, namespace.as_deref()).await?;
    }
    if refused.is_some() || !counts_as_use(status) {
        sqlx::query(
            "DELETE FROM dispatch_policy_uses WHERE id = \
               (SELECT id FROM dispatch_policy_uses WHERE session_id = $1 \
                ORDER BY id DESC LIMIT 1)",
        )
        .bind(sid)
        .execute(&mut *tx)
        .await?;
    }
    if refused.is_none() && !counts_as_use(status) && dedup_key.as_deref() != Some(sid.as_str()) {
        records::delete(&mut *tx, sid).await?;
    } else {
        let advanced = sqlx::query(
            // `failed` beside a pending row: reported lost, and answered after all.
            "UPDATE dispatch_records SET outcome = $2, detail = $3, end_reason = NULL \
             WHERE session_id = $1 AND outcome IN ('pending', 'failed')",
        )
        .bind(sid)
        .bind(if refused.is_some() { "refused" } else { "forwarded" })
        .bind(refused)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        if advanced && refused.is_none() {
            records::set_queued(&mut *tx, sid, status == "queued", None).await?;
            if let Some(exposure) = exposure {
                records::set_exposure(&mut *tx, sid, *exposure).await?;
            }
        }
    }
    tx.commit().await?;
    Ok(if refused.is_some() {
        Reconciled::Refused
    } else {
        Reconciled::Forwarded { dispatcher: dispatcher_name }
    })
}

/// The notice the live path sends on a forward, for a dispatch confirmed only
/// by a late or replayed reply.
#[must_use]
pub fn reconciled_notice(
    dispatcher: &str,
    reply: &cctui_proto::ws::DispatcherFrameUp,
) -> Option<DispatchNotification> {
    let cctui_proto::ws::DispatcherFrameUp::DispatchResult {
        session_id,
        handle,
        namespace,
        status,
        error: None,
        ..
    } = reply
    else {
        return None;
    };
    Some(DispatchNotification {
        event: DispatchEvent::Forwarded,
        session_id: session_id.clone(),
        title: format!("Dispatch forwarded → {dispatcher}"),
        message: format!(
            "session: {session_id}\nhandle: {handle}\nnamespace: {}\nstatus: {}\n\
             confirmed by a reply that arrived after the dispatch was reported unconfirmed",
            namespace.as_deref().unwrap_or("-"),
            status.as_deref().unwrap_or("dispatched"),
        ),
        owner: None,
        registered: false,
    })
}

/// The answer to a dispatch that may have started a worker: a gateway timeout,
/// never a refusal, naming the `session_id` a retry must send to join the run:
/// the caller's own, not the fresh UUID a readable id was given.
fn unconfirmed(session_id: &str, e: &DispatchError) -> (StatusCode, Json<ApiError>) {
    (
        StatusCode::GATEWAY_TIMEOUT,
        Json(ApiError {
            error: format!(
                "{e}; the worker may still start: retry with session_id {session_id} to join it"
            ),
        }),
    )
}

/// Whether a forward failed without proof that no worker exists.
fn outcome_unknown(out: &DispatchResult<Forwarded>) -> bool {
    matches!(out, Err((StatusCode::GATEWAY_TIMEOUT, _)))
}

fn notify_forwarded(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    v: &ValidatedDispatch,
    h: &crate::dispatchers::DispatchHandle,
) {
    state.notify(DispatchNotification {
        event: DispatchEvent::Forwarded,
        session_id: v.session_id.clone(),
        title: format!("Dispatch forwarded → {}", req.dispatcher),
        message: format!(
            "user: {}\nsession: {}\nhandle: {}\nnamespace: {}\nstatus: {}",
            v.caller,
            v.session_id,
            h.handle,
            h.namespace.as_deref().unwrap_or("-"),
            h.status.as_deref().unwrap_or("dispatched"),
        ),
        owner: None,
        registered: false,
    });
}

fn accepted(v: &ValidatedDispatch, handle: crate::dispatchers::DispatchHandle) -> Forwarded {
    (
        StatusCode::ACCEPTED,
        Json(DispatchResponse {
            session_id: v.session_id.clone(),
            dispatcher: v.dispatcher.id().to_string(),
            handle: handle.handle,
            namespace: handle.namespace,
            // Surface the dispatcher's outcome verbatim so a re-dispatch onto a
            // terminal Job reads as `redispatched` (a fresh run) rather than a
            // misleading `dispatched`. Older dispatchers omit it →
            // preserve the historical `dispatched`.
            status: handle.status.unwrap_or_else(|| "dispatched".into()),
            queue_position: handle.queue_position,
            exposure: handle.exposure,
        }),
    )
}

/// Answer `deduplicated` before any prep when a live worker holds the dedup key.
///
/// No key or token is minted and nothing is registered or recorded, as a
/// deduplicated forward leaves nothing of its own behind.
#[tracing::instrument(target = "otel", skip_all)]
async fn deduplicated_early(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    v: &ValidatedDispatch,
    user: Option<uuid::Uuid>,
) -> Option<Forwarded> {
    let enrolled = v.enrolled.as_ref()?;
    let spec = DispatchSpec {
        session_id: &v.session_id,
        timeout_minutes: req.timeout,
        reply_url: None,
        dedup_key: Some(v.dedup_key.as_deref()?),
        payload: &v.forwarded_payload,
    };
    let joined = enrolled.dedup_check(&spec).instrument(step("dedup_check")).await?;
    notify_forwarded(state, req, v, &joined);
    Some(naming_the_joined_session(state, v, user, accepted(v, joined)).await)
}

/// Name the session of the worker a `deduplicated` dispatch joined.
///
/// A readable id gets a fresh session id per dispatch, so the one of a repeat
/// never runs. The answer stays as it is when the running session is unknown.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %v.session_id))]
async fn naming_the_joined_session(
    state: &impl DispatchContext,
    v: &ValidatedDispatch,
    user: Option<uuid::Uuid>,
    out: Forwarded,
) -> Forwarded {
    let (status, Json(mut reply)) = out;
    if !counts_as_use(&reply.status) && v.dedup_key.as_deref() != Some(v.session_id.as_str()) {
        let holder = crate::store::dispatch_records::session_holding(
            state.dispatch_pool(),
            user,
            v.dispatcher.id(),
            &reply.handle,
        )
        .await;
        match holder {
            Ok(Some(session_id)) => reply.session_id = session_id,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(handle = %reply.handle, error = %e, "joined session not looked up");
            }
        }
    }
    (status, Json(reply))
}

/// Refuse `additions` that weaken a rule of an account the dispatch is about
/// to mint for, before any worker credential exists.
///
/// Only accounts `user` owns count: the worker never carries another owner's rules.
#[tracing::instrument(target = "otel", skip_all)]
async fn refuse_weakened_account_rules(
    state: &impl DispatchContext,
    user: uuid::Uuid,
    mints: &[ProviderRow],
    additions: Vec<cctui_proto::hook_policy::HookRule>,
) -> DispatchResult<()> {
    use cctui_proto::hook_policy::{HookRule, effective_rules, no_direct_harness_rule};
    if additions.is_empty() || mints.is_empty() {
        return Ok(());
    }
    let ids: Vec<uuid::Uuid> = mints.iter().map(|row| row.id).collect();
    let stored: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT DISTINCT ON (p.account_id) p.hooks \
         FROM account_providers ap \
         JOIN accounts a ON a.id = ap.account_id \
         JOIN account_tool_policies p ON p.account_id = ap.account_id \
         WHERE ap.id = ANY($1) AND a.user_id = $2 \
         ORDER BY p.account_id",
    )
    .bind(&ids)
    .bind(user)
    .fetch_all(state.dispatch_pool())
    .await
    .map_err(|error| {
        tracing::error!(%error, "account hook rules lookup failed");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError { error: "could not read the worker's account hook rules".into() }),
        )
    })?;
    let mut inherited = vec![no_direct_harness_rule()];
    let mut account = Vec::new();
    for value in stored {
        if let Ok(more) = serde_json::from_value::<Vec<HookRule>>(value) {
            account.extend(more);
        }
    }
    inherited.extend(
        cctui_proto::hook_policy::normalize_rules(account)
            .map_err(|e| bad_request(format!("the worker's accounts together: {e}")))?,
    );
    effective_rules(&inherited, additions).map(drop).map_err(|e| bad_request(e.to_string()))
}

/// The user a dispatch belongs to, admins included; `None` only for the env
/// admin token, whose reserved user is no one.
#[must_use]
pub fn dispatching_user(ctx: &AuthContext) -> Option<uuid::Uuid> {
    (!ctx.user_id.is_nil()).then_some(ctx.user_id)
}

/// Authorize, prepare and forward a dispatch through shared execution services.
///
/// validate → resolve identity/accounts → execute. The shared dispatch-machine
/// identity + account routing key on the AUTHENTICATED USER — `ctx.user_id`,
/// NOT `owner_filter()`, which is a query-result scoping switch that returns
/// `None` for admins. Only the env admin token has no real user (`user_id` is
/// nil); it dispatches without the shared identity.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn execute_dispatch(
    state: &impl DispatchContext,
    ctx: &AuthContext,
    credential: Credential<'_>,
    mut req: DispatchRequest,
) -> DispatchResult<Forwarded> {
    let real_user = dispatching_user(ctx);
    let policy = match real_user {
        Some(uid) => {
            crate::dispatch_policy::enforce(state.dispatch_pool(), uid, &mut req)
                .instrument(step("enforce"))
                .await?
        }
        None => None,
    };
    let granted = policy.as_ref().map_or(&[][..], |p| p.rules.identities.as_slice());
    let mut v = validate_dispatch(state, ctx, &req, granted).await?;
    let additions = cctui_server_kernel::accounts_types::dispatch_additions(&req.payload)
        .map_err(|e| bad_request(e.to_string()))?;
    if let Some(joined) = deduplicated_early(state, &req, &v, real_user).await {
        return Ok(joined);
    }

    if let Some(uid) = real_user {
        let routing = resolve_account_routing(state, &req, uid, &mut v.forwarded_payload).await?;
        refuse_weakened_account_rules(state, uid, &routing.mints, additions).await?;
        let worker = (req.timeout, v.enrolled.as_ref().map(|e| e.dispatcher_id()));
        let payload = &mut v.forwarded_payload;
        inject_worker_credential(state, ctx, credential, &v.session_id, worker, payload).await?;
        mint_gateway_env(state, routing.mints, &v.session_id, &mut v.forwarded_payload).await?;
        if let Some(pool_id) = routing.bound_pool {
            crate::hooks::DispatchAccountResolution::stamp_pool(state, &v.session_id, pool_id)
                .instrument(step("stamp_pool"))
                .await;
        }
    }

    attach_hook_policy(state, &req, &v.session_id, &mut v.forwarded_payload).await?;
    let callback = state
        .register_completion_webhook(ctx, &req, &v.session_id)
        .instrument(step("register_completion_webhook"))
        .await;
    persist_spawn_capability(state, &v.session_id, &mut v.forwarded_payload, policy.is_some())
        .await?;
    state
        .remember_dispatch_context(ctx, &req, &v.session_id)
        .instrument(step("remember_dispatch_context"))
        .await;
    let record = crate::store::dispatch_records::NewRecord::from_request(
        &v.session_id,
        real_user,
        &req,
        v.forwarded_payload.get("name").and_then(serde_json::Value::as_str),
        payload_adapter(&req.payload),
    );
    let bound = real_user.zip(policy.as_ref().map(|p| &p.rules));
    let out = forward_within_policy(state.dispatch_pool(), bound, &v.session_id, || {
        forward_recorded(state, &req, &v, &record)
    })
    .await;
    if let Some(written_at) = callback
        && out.is_err()
        && !outcome_unknown(&out)
    {
        crate::webhook::forget_unplaced(state.dispatch_pool(), &v.session_id, written_at).await;
    }
    out
}

/// A dispatch step implemented outside this module, exported under `name`.
fn step(name: &'static str) -> tracing::Span {
    tracing::info_span!(
        target: "otel",
        "dispatch_step",
        otel.name = name,
        code.function.name = name
    )
}

/// A `deduplicated` dispatch joined a run that is still going and already
/// counted; every other outcome, `redispatched` included, starts a fresh run.
fn counts_as_use(status: &str) -> bool {
    status != "deduplicated"
}

fn cap_refused(
    uid: uuid::Uuid,
    rule: crate::dispatch_policy::Rule,
    detail: String,
) -> (StatusCode, Json<ApiError>) {
    let v = crate::dispatch_policy::Violation { rule, detail };
    tracing::warn!(%uid, "dispatch refused: {v}");
    (StatusCode::FORBIDDEN, Json(ApiError { error: v.to_string() }))
}

/// Reserve policy capacity before forwarding and refund failed or deduplicated uses.
///
/// Forward a policy-bound dispatch only once its use is reserved against the
/// caps, refunding the use when the forward provably placed nothing or joins
/// a counted run.
///
/// The reservation is a short per-user locked transaction, so no connection
/// is held across the forward. Without a policy, `forward` runs as is.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn forward_within_policy<F, Fut>(
    pool: &sqlx::PgPool,
    bound: Option<(uuid::Uuid, &cctui_proto::api::admin::DispatchPolicyRules)>,
    session_id: &str,
    forward: F,
) -> DispatchResult<Forwarded>
where
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future<Output = DispatchResult<Forwarded>> + Send,
{
    use crate::dispatch_policy::Rule;
    use crate::store::dispatch_policies::{Reservation, release_use, reserve_use};
    let Some((uid, rules)) = bound else {
        return forward().await;
    };
    let reserved = reserve_use(pool, uid, session_id, rules.max_concurrent, rules.daily_cap)
        .await
        .map_err(|e| {
            tracing::error!(%uid, error = %e, "dispatch policy use reservation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiError { error: "could not evaluate dispatch policy".into() }),
            )
        })?;
    let use_id = match reserved {
        Reservation::Granted(id) => id,
        Reservation::OverConcurrency { live, max } => {
            return Err(cap_refused(
                uid,
                Rule::Concurrency,
                format!("{live} dispatched sessions are still live; the limit is {max}"),
            ));
        }
        Reservation::OverDailyCap { today, cap } => {
            return Err(cap_refused(
                uid,
                Rule::DailyCap,
                format!("{today} dispatches today; the daily cap is {cap}"),
            ));
        }
    };
    let out = forward().await;
    if !out.as_ref().is_ok_and(|(_, r)| counts_as_use(&r.status))
        && !outcome_unknown(&out)
        && let Err(e) = release_use(pool, use_id).await
    {
        tracing::warn!(%uid, session = %session_id, error = %e, "dispatch policy use not refunded");
    }
    out
}

fn names_callback(req: &DispatchRequest) -> bool {
    [&req.notify_url, &req.reply_url].into_iter().flatten().any(|url| !url.trim().is_empty())
}

/// A replay that coalesced onto another session's run leaves no record: its
/// own session never registers.
#[tracing::instrument(target = "otel", skip_all)]
async fn forward_recorded(
    state: &impl DispatchContext,
    req: &DispatchRequest,
    v: &ValidatedDispatch,
    record: &crate::store::dispatch_records::NewRecord,
) -> DispatchResult<Forwarded> {
    use crate::store::dispatch_records as records;
    let sid = v.session_id.as_str();
    if let Err(e) = records::insert(state.dispatch_pool(), record).await {
        tracing::warn!(session = %sid, error = %e, "dispatch record not stored");
    }
    let pool = state.dispatch_pool();
    let spent = names_callback(req) && crate::webhook::is_spent(pool, sid).await;
    let out = forward_dispatch(state, req, v).await;
    if spent
        && let Some(owner) = record.user_id
        && out.as_ref().is_ok_and(|(_, r)| counts_as_use(&r.status))
    {
        crate::webhook::rearm(pool, sid, owner).await;
    }
    let settled = match &out {
        Ok((_, r)) if !counts_as_use(&r.status) && v.dedup_key.as_deref() != Some(sid) => {
            records::delete(state.dispatch_pool(), sid).await
        }
        Ok((_, r)) => {
            let forwarded =
                match records::set_outcome(state.dispatch_pool(), sid, "forwarded", None).await {
                    Ok(()) if r.status == "queued" => {
                        records::set_queued(state.dispatch_pool(), sid, true, None).await.map(drop)
                    }
                    other => other,
                };
            match (forwarded, r.exposure) {
                (Ok(()), Some(exposure)) => {
                    records::set_exposure(state.dispatch_pool(), sid, exposure).await
                }
                (forwarded, _) => forwarded,
            }
        }
        Err((StatusCode::GATEWAY_TIMEOUT, e)) => sqlx::query(
            "UPDATE dispatch_records SET detail = $2 \
                 WHERE session_id = $1 AND outcome = 'pending'",
        )
        .bind(sid)
        .bind(&e.error)
        .execute(state.dispatch_pool())
        .await
        .map(drop),
        Err((_, e)) => {
            records::set_outcome(state.dispatch_pool(), sid, "refused", Some(e.error.as_str()))
                .await
        }
    };
    if let Err(e) = settled {
        tracing::warn!(session = %sid, error = %e, "dispatch record outcome not stored");
    }
    Ok(naming_the_joined_session(state, v, record.user_id, out?).await)
}

#[must_use]
pub fn payload_adapter(payload: &serde_json::Value) -> Option<&str> {
    ["adapter", "adapter_id"]
        .into_iter()
        .filter_map(|key| payload.get(key).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
}

#[cfg(test)]
mod alias_tests {
    use cctui_server_kernel::accounts_types::ProviderRow;
    use serde_json::json;

    use super::{alias_rows, pick_model_alias};

    fn row(
        provider: &str,
        aliases: Option<serde_json::Value>,
        models: Option<serde_json::Value>,
    ) -> ProviderRow {
        ProviderRow {
            id: uuid::Uuid::new_v4(),
            provider: provider.to_owned(),
            model_aliases: aliases,
            models,
        }
    }

    fn account() -> Vec<ProviderRow> {
        let catalog = json!([{"model": "kimi-k3", "label": "Kimi K3"}]);
        let anthropic = json!({"opus": "claude-opus-5-5", "fable": "claude-fable-5-1"});
        let openai = json!({"sol": "gpt-sol", "luna": "gpt-luna", "astra": "gpt-astra"});
        vec![
            row("fireworks", None, Some(catalog)),
            row("anthropic", Some(anthropic), None),
            row("openai", Some(openai), None),
        ]
    }

    fn dispatched(rows: &[ProviderRow], hint: Option<&str>, raw: &str) -> String {
        let candidates: Vec<_> =
            alias_rows(rows, hint).into_iter().map(|r| (r, raw.to_owned())).collect();
        pick_model_alias(&candidates, hint.is_some(), raw)
    }

    #[test]
    fn unaliased_claude_models_are_never_captured_by_the_fireworks_catalog() {
        let rows = account();
        for raw in ["claude-haiku-5-5", "haiku", "claude-opus-5-5"] {
            assert_eq!(dispatched(&rows, None, raw), raw, "{raw} must pass through");
            assert_eq!(dispatched(&rows, Some("anthropic"), raw), raw, "{raw} must pass through");
        }
    }

    #[test]
    fn bare_dispatch_still_rewrites_explicit_aliases_and_catalog_labels() {
        let rows = account();
        assert_eq!(dispatched(&rows, None, "opus"), "claude-opus-5-5");
        assert_eq!(dispatched(&rows, None, "sol"), "gpt-sol");
        assert_eq!(dispatched(&rows, None, "Kimi K3"), "kimi-k3");
    }

    #[test]
    fn fireworks_hint_resolves_an_unknown_model_through_the_catalog_like_a_spawn() {
        let rows = account();
        assert_eq!(dispatched(&rows, Some("fireworks"), "something-unlisted"), "kimi-k3");
        assert_eq!(dispatched(&rows, Some("fireworks"), "Kimi K3"), "kimi-k3");
    }

    #[test]
    fn anthropic_hint_rewrites_an_anthropic_alias() {
        let rows = account();
        assert_eq!(dispatched(&rows, Some("anthropic"), "opus"), "claude-opus-5-5");
    }

    #[test]
    fn a_hint_only_consults_that_familys_row() {
        let rows = account();
        assert_eq!(dispatched(&rows, Some("openai"), "opus"), "opus");
        assert_eq!(dispatched(&rows, Some("anthropic"), "sol"), "sol");
        let hinted: Vec<&str> =
            alias_rows(&rows, Some("openai")).iter().map(|r| r.family().label()).collect();
        assert_eq!(hinted, vec!["openai"]);
        let bare: Vec<&str> = alias_rows(&rows, None).iter().map(|r| r.family().label()).collect();
        assert_eq!(bare, vec!["anthropic", "openai", "fireworks"]);
    }
}

#[cfg(test)]
mod dedup_key_tests {
    use uuid::Uuid;

    use super::{resolve_dispatch_session_id, users_dedup_key};

    fn key_of(user: Uuid, logical: &str) -> String {
        let (session_id, _, key) = resolve_dispatch_session_id(Some(logical));
        users_dedup_key(user, &session_id, key.unwrap())
    }

    #[test]
    fn a_readable_id_is_shared_by_one_users_dispatches_only() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        assert_eq!(key_of(a, "review-PR-12"), key_of(a, "review-PR-12"));
        assert_ne!(key_of(a, "review-PR-12"), key_of(b, "review-PR-12"));
        assert_ne!(key_of(a, "review-PR-12"), key_of(a, "review-PR-13"));
    }

    #[test]
    fn a_uuid_stays_the_key_of_its_own_session() {
        let session = Uuid::from_u128(3).to_string();
        assert_eq!(key_of(Uuid::from_u128(1), &session), session);
    }
}

#[cfg(test)]
mod response_tests {
    use async_trait::async_trait;

    use super::{ValidatedDispatch, accepted};
    use crate::dispatchers::{DispatchError, DispatchHandle, DispatchSpec, Dispatcher};

    struct Fake;

    #[async_trait]
    impl Dispatcher for Fake {
        fn id(&self) -> &'static str {
            "k8s"
        }

        async fn dispatch(&self, _: &DispatchSpec<'_>) -> Result<DispatchHandle, DispatchError> {
            Err(DispatchError::Unsupported("dispatch".into()))
        }
    }

    fn answered(status: &str, queue_position: Option<u32>) -> (String, Option<u32>) {
        let v = ValidatedDispatch {
            dispatcher: std::sync::Arc::new(Fake),
            enrolled: None,
            session_id: "s".into(),
            dedup_key: Some("k".into()),
            caller: "c".into(),
            forwarded_payload: serde_json::Value::Null,
        };
        let handle = DispatchHandle {
            handle: "jobs/w".into(),
            namespace: None,
            status: Some(status.into()),
            queue_position,
            exposure: None,
        };
        let (_, axum::Json(r)) = accepted(&v, handle);
        (r.status, r.queue_position)
    }

    #[test]
    fn a_resend_onto_a_queued_run_answers_deduplicated_with_its_position() {
        assert_eq!(answered("deduplicated", Some(2)), ("deduplicated".into(), Some(2)));
        assert_eq!(answered("deduplicated", None), ("deduplicated".into(), None));
    }

    #[test]
    fn the_dispatch_that_creates_a_queued_run_answers_queued_with_its_position() {
        assert_eq!(answered("queued", Some(1)), ("queued".into(), Some(1)));
        assert_eq!(answered("dispatched", None), ("dispatched".into(), None));
    }
}
