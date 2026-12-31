use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use sqlx::PgPool;
use uuid::Uuid;

use crate::store::client_keys::{self, CLIENT_KIND};

/// A resolved principal, its credential kind and, for a dispatched worker's
/// key, its session.
#[derive(Debug, Clone)]
pub struct Principal {
    pub ctx: AuthContext,
    pub bound: Option<String>,
    pub kind: KeyKind,
}

/// What sort of credential authenticated a request. Inserted as a request
/// extension next to [`AuthContext`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyKind {
    /// A person's key: user, admin, passkey or device sign-in.
    Human,
    Machine,
    Dispatcher,
    /// A dispatched worker's session-bound key.
    Worker,
    /// A host-minted plugin token, confined to that plugin's backend proxy.
    Plugin(String),
    /// A program's key, confined to [`client_route`]: it starts sessions with one
    /// profile in one folder of one machine and reaches no others.
    Client(ClientGrant),
}

/// What a [`KeyKind::Client`] key is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientGrant {
    pub key_id: Uuid,
    pub label: Option<String>,
    pub profile_id: Uuid,
    pub machine_id: Uuid,
    pub working_dir: String,
}

impl KeyKind {
    #[must_use]
    pub const fn is_human(&self) -> bool {
        matches!(self, Self::Human)
    }

    /// The kind a bare [`AuthContext`] implies, for callers that built one
    /// without resolving a key.
    #[must_use]
    pub const fn inferred(ctx: &AuthContext) -> Self {
        if ctx.machine_id.is_some() { Self::Machine } else { Self::Human }
    }

    /// The grant of a client key, `None` for any other.
    #[must_use]
    pub const fn client(&self) -> Option<&ClientGrant> {
        match self {
            Self::Client(grant) => Some(grant),
            _ => None,
        }
    }

    /// `None` for a client key: its kind is what `client_keys` binds it to, and
    /// without that it is no key at all.
    fn classify(kind: &str, label: Option<&str>, machine: bool, dispatcher: bool) -> Option<Self> {
        Some(match kind {
            CLIENT_KIND => return None,
            "ephemeral" => Self::Worker,
            _ if dispatcher || kind == "dispatcher" => Self::Dispatcher,
            "plugin" => Self::Plugin(plugin_of_label(label).unwrap_or_default().to_owned()),
            _ if machine || kind == "machine" => Self::Machine,
            _ => plugin_of_label(label).map_or(Self::Human, |id| Self::Plugin(id.to_owned())),
        })
    }
}

/// Whether a principal is a person holding `read`: the gate for human-only
/// routes and the browser and voice sockets.
#[must_use]
pub fn human_reader(ctx: &AuthContext, kind: &KeyKind) -> bool {
    kind.is_human() && ctx.machine_id.is_none() && ctx.has(Scope::Read)
}

/// Whether a principal is a program with a client key that may read: admitted
/// beside a [`human_reader`] where the route or socket narrows what it reaches.
#[must_use]
pub fn client_reader(ctx: &AuthContext, kind: &KeyKind) -> bool {
    matches!(kind, KeyKind::Client(_)) && ctx.machine_id.is_none() && ctx.has(Scope::Read)
}

pub(crate) fn plugin_of_label(label: Option<&str>) -> Option<&str> {
    label?.strip_prefix("plugin:")
}

/// Cache TTL for positive auth lookups. Bounds revocation latency when a
/// peer replica misses the purge broadcast.
const CACHE_TTL: Duration = Duration::from_secs(30);

/// Cache TTL for misses. A purge on this replica drops them, and a mint here
/// clears its own hash, so this only bounds a replica that cached a miss for a
/// hash later minted elsewhere — a token nobody could have presented before it
/// was minted.
const MISS_TTL: Duration = Duration::from_secs(10);

/// Misses one replica keeps; the hash space is the caller's to choose.
const MISS_CAP: usize = 10_000;

/// Every token this server mints starts with it; anything else, bar an env
/// admin token, is refused before the database is asked.
pub const TOKEN_PREFIX: &str = "cctui_";

/// Failed credential checks one caller may make per minute before the next
/// unknown credential is answered `429` without a lookup.
pub const AUTH_FAILURES_PER_MIN: usize = 30;

const LOGIN_PATH: &str = "/api/v1/auth/login";
/// Browser exchange of a Cloudflare Access assertion.
pub const CF_ACCESS_LOGIN_PATH: &str = "/api/v1/auth/cf-access";

#[derive(Clone, Copy)]
struct Miss {
    expires: Instant,
    epoch: u64,
}

type MissCache = Mutex<HashMap<String, Miss>>;

/// Every live [`AuthConfig`]'s miss cache, so [`register_key`] can clear the
/// hash it mints from all of them.
static MISS_CACHES: Mutex<Vec<Weak<MissCache>>> = Mutex::new(Vec::new());

fn forget_miss(hash: &str) {
    let caches = MISS_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
    for cache in caches.iter().filter_map(Weak::upgrade) {
        cache.lock().unwrap_or_else(PoisonError::into_inner).remove(hash);
    }
}

/// A principal and the instant its key stops authenticating, if it expires.
struct Lookup {
    principal: Principal,
    deadline: Option<Instant>,
}

impl From<Principal> for Lookup {
    fn from(principal: Principal) -> Self {
        Self { principal, deadline: None }
    }
}

impl Lookup {
    fn live(&self, now: Instant) -> bool {
        self.deadline.is_none_or(|deadline| deadline > now)
    }
}

/// When a lookup made at `now` leaves the cache: after [`CACHE_TTL`], or at
/// its key's deadline if that comes first.
fn cache_expiry(now: Instant, deadline: Option<Instant>) -> Instant {
    deadline.map_or(now + CACHE_TTL, |deadline| deadline.min(now + CACHE_TTL))
}

/// The deadline of a key the database gave `secs` left to live, counted from
/// `asked`, taken before the query so the deadline is never late.
fn deadline(asked: Instant, secs: f64) -> Instant {
    asked + Duration::try_from_secs_f64(secs).unwrap_or(Duration::ZERO)
}

#[cfg(test)]
tokio::task_local! {
    /// A pause between reading a key's row and reading its grants.
    static SLOW_GRANTS: Duration;
}

/// The principal [`worker_key_gate`] resolved, so [`auth_middleware`] does not
/// resolve the same credential again.
#[derive(Clone)]
struct Resolved(Option<Principal>);

/// What to drop from a replica's caches.
///
/// One auth token hash, the whole auth cache (scope edits, user revoke/disable,
/// where the affected hashes aren't tracked), a session's tool-guard lookup, or
/// an account's tool policy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CachePurge {
    Key { key_hash: String },
    All,
    ToolGuardSession { session_id: String },
    ToolPolicy { account_id: Uuid },
}

/// Drops this replica's tool-guard caches for a `ToolGuardSession` or
/// `ToolPolicy` purge. Installed by the caches on first use, so a replica that
/// never built them has nothing to drop.
static TOOL_GUARD_PURGE: OnceLock<fn(&CachePurge)> = OnceLock::new();

pub fn install_tool_guard_purge(purge: fn(&CachePurge)) {
    let _ = TOOL_GUARD_PURGE.set(purge);
}

/// Carries a local purge to the other replicas.
///
/// Best-effort: a peer that misses it serves its entry until the cache TTL.
pub trait PurgeRelay: Send + Sync {
    fn relay(&self, purge: CachePurge);
}

/// The deliberately small scope set; can't easily un-split.
///
/// `admin` implies the cross-user god-view; the rest are capability flags
/// intersected per request. `spawn` starts, resumes and forks sessions;
/// `dispatch` routes work through dispatchers, webhooks and the inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    Read,
    Spawn,
    Dispatch,
    Enroll,
    Admin,
}

impl Scope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Spawn => "spawn",
            Self::Dispatch => "dispatch",
            Self::Enroll => "enroll",
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Self::Read),
            "spawn" => Some(Self::Spawn),
            "dispatch" => Some(Self::Dispatch),
            "enroll" => Some(Self::Enroll),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    /// Every scope, for the seeded admin ceiling/grant and for building UI lists.
    #[must_use]
    pub const fn all() -> [Self; 5] {
        [Self::Read, Self::Spawn, Self::Dispatch, Self::Enroll, Self::Admin]
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Resolved identity for one authenticated request.
///
/// Everyone is a real user: `user_id` is always present, admin is just a user holding the
/// `admin` scope. `scopes` is the effective set = `key_acls` ∩ `user_acls`.
#[derive(Debug, Clone)]
pub struct AuthContext {
    pub user_id: Uuid,
    /// The resolved key's id. Carried for auditing / future per-key routing;
    /// not every consumer reads it.
    #[allow(dead_code)]
    pub key_id: Uuid,
    /// Set when the resolved key is a machine key, so the archive/skills
    /// machine paths keep working. `None` for user/dispatcher/admin keys.
    pub machine_id: Option<Uuid>,
    pub scopes: BTreeSet<Scope>,
    /// When the resolved key stops authenticating; `None` never expires.
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl AuthContext {
    #[must_use]
    pub fn has(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    #[must_use]
    pub fn is_admin(&self) -> bool {
        self.has(Scope::Admin)
    }

    /// Require a scope; 403 otherwise. The single guard all routes collapse to.
    pub fn requires(&self, scope: Scope) -> Result<(), StatusCode> {
        if self.has(scope) { Ok(()) } else { Err(StatusCode::FORBIDDEN) }
    }

    /// The uniform owner FILTER for self-scoped list/search/stats queries — NOT
    /// a magic value. It returns:
    ///   * `None` for an admin — the filter is **disabled**, so the query sees
    ///     every row (the god-view);
    ///   * `Some(user_id)` for everyone else — the filter scopes rows to the
    ///     caller.
    ///
    /// Routes bind it into the existing `WHERE $1::uuid IS NULL OR user_id = $1`
    /// predicate: a `NULL` bind (admin) makes the predicate always true; a
    /// `Some` bind narrows to the caller's rows. This expresses row filtering,
    /// which the per-object `Resource` guard (a yes/no gate) cannot — so
    /// list/batch endpoints keep using this rather than the guard.
    #[must_use]
    pub fn owner_filter(&self) -> Option<Uuid> {
        if self.is_admin() { None } else { Some(self.user_id) }
    }
}

#[derive(Clone)]
struct CacheEntry {
    principal: Principal,
    expires: Instant,
}

/// The session a dispatched worker's key is bound to, set on requests made with
/// such a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundSession(pub String);

/// The only scope a dispatched worker's key keeps.
#[must_use]
pub fn worker_key_scopes(scopes: &BTreeSet<Scope>) -> BTreeSet<Scope> {
    scopes.iter().copied().filter(|s| *s == Scope::Read).collect()
}

/// Where a session-bound worker key may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerRoute<'a> {
    Denied,
    Open,
    /// Only for this session or one it spawned.
    Session(&'a str),
}

/// The daemon-facing routes a dispatched worker uses, plus the session list its
/// liveness probe reads (filtered to its own session).
#[must_use]
pub fn worker_route<'a>(method: &http::Method, path: &'a str) -> WorkerRoute<'a> {
    const OPEN: &[&str] = &[
        "/api/v1/version",
        "/api/v1/manifest/daemon",
        "/api/v1/daemon/auth",
        "/api/v1/daemon/ws",
        "/api/v1/daemon/version",
    ];
    const OPEN_UNDER: &[&str] =
        &["/api/v1/daemon/binary/", "/api/v1/daemon/blobs/", "/api/v1/daemon/update-hook/"];
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    if path.contains('%') || segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return WorkerRoute::Denied;
    }
    if OPEN.contains(&path)
        || (path == "/api/v1/sessions" && *method == http::Method::GET)
        || OPEN_UNDER.iter().any(|p| path.starts_with(p) && segments.len() == 5)
        || matches!(segments.as_slice(), ["api", "v1", "dispatch", _, "env"])
    {
        return WorkerRoute::Open;
    }
    match segments.as_slice() {
        ["api", "v1", "daemon", "sessions", id, _, ..] => WorkerRoute::Session(id),
        _ => WorkerRoute::Denied,
    }
}

/// Where a client key may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientRoute<'a> {
    Denied,
    Open,
    /// Only for a session this very key started.
    Session(&'a str),
}

/// The routes of a client key. Everything not named here is denied, routes
/// added later included.
#[must_use]
pub fn client_route<'a>(method: &http::Method, path: &'a str) -> ClientRoute<'a> {
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    if path.contains('%') || segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return ClientRoute::Denied;
    }
    let ["api", "v1", rest @ ..] = segments.as_slice() else { return ClientRoute::Denied };
    match (method.as_str(), rest) {
        ("GET", ["version" | "ws"] | ["lending", "orders"] | ["client", "models"])
        | (
            "POST",
            ["sessions", "spawn"] | ["voice", "transcribe" | "speak"] | ["auth", "logout"],
        ) => ClientRoute::Open,
        ("GET", ["sessions", id] | ["sessions", id, "text"])
        | ("POST", ["sessions", id, "message" | "interrupt" | "archive"]) => {
            ClientRoute::Session(id)
        }
        _ => ClientRoute::Denied,
    }
}

/// The plugin whose backend proxy `path` addresses, if it is one.
#[must_use]
pub fn plugin_backend_route(path: &str) -> Option<&str> {
    match path.strip_prefix('/')?.split('/').collect::<Vec<_>>().as_slice() {
        ["api", "v1", "plugins", id, "backend", rest @ ..]
            if !id.is_empty()
                && rest.first().is_some_and(|s| !s.is_empty())
                && !id.contains('%') =>
        {
            Some(id)
        }
        _ => None,
    }
}

/// Whether `id` was spawned, directly or further down, by session `root`.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
pub async fn session_descends_from(
    pool: &PgPool,
    id: &str,
    root: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE up(id, depth) AS ( \
             SELECT parent_id, 1 FROM spawn_tree_grants WHERE child_id = $1 \
             UNION \
             SELECT g.parent_id, up.depth + 1 FROM spawn_tree_grants g \
             JOIN up ON g.child_id = up.id WHERE up.depth < 64) \
         SELECT EXISTS (SELECT 1 FROM up WHERE id = $2)",
    )
    .bind(id)
    .bind(root)
    .fetch_one(pool)
    .await
}

/// Resolves the request's credential once for every layer below it.
///
/// Throttles callers that keep presenting bad ones (including to `POST
/// /auth/login`), and confines a dispatched worker's key to its own session's
/// daemon routes, a plugin host token to its plugin's backend proxy, a client
/// key to [`client_route`] and a machine's key to its side of an isolated
/// machine's border.
pub async fn worker_key_gate(
    axum::extract::State(config): axum::extract::State<AuthConfig>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if request.uri().path().starts_with("/gateway/") {
        return Ok(next.run(request).await);
    }
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0);
    let caller = crate::client_addr::caller_key(request.headers(), peer, config.trusted_hops);
    let cf_access = request.uri().path() == CF_ACCESS_LOGIN_PATH;
    if request.method() != http::Method::POST || (!cf_access && request.uri().path() != LOGIN_PATH)
    {
        return confine(&config, &caller, request, next).await;
    }
    if config.failures_saturated(&caller) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let response = confine(&config, &caller, request, next).await?;
    if response.status() == StatusCode::UNAUTHORIZED
        || (cf_access && response.status() == StatusCode::FORBIDDEN)
    {
        config.record_failure(&caller);
    }
    Ok(response)
}

/// The answer to a client key outside its routes and sessions; the same for a
/// session of somebody else and one that is not there.
const CLIENT_REFUSED: &str =
    "a client key reaches only the sessions it started, on the routes it is made for";

async fn confine(
    config: &AuthConfig,
    caller: &str,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let path = request.uri().path().to_owned();
    let Some(token) = bearer_or_cookie(request.headers()) else {
        return Ok(next.run(request).await);
    };
    let principal = config.validate_for(&token, caller).await?;
    request.extensions_mut().insert(Resolved(principal.clone()));
    let Some(principal) = principal else {
        return Ok(next.run(request).await);
    };
    if let KeyKind::Plugin(plugin) = &principal.kind {
        return if plugin_backend_route(&path).is_some_and(|id| id == plugin) {
            Ok(next.run(request).await)
        } else {
            Err(StatusCode::FORBIDDEN)
        };
    }
    if let KeyKind::Client(grant) = &principal.kind {
        let allowed = match client_route(request.method(), &path) {
            ClientRoute::Denied => false,
            ClientRoute::Open => true,
            ClientRoute::Session(id) => {
                client_keys::owns(&config.pool, grant.key_id, id).await.map_err(|e| {
                    tracing::warn!("client session lookup failed: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?
            }
        };
        return if allowed {
            Ok(next.run(request).await)
        } else {
            Ok(crate::error::AppError::forbidden(CLIENT_REFUSED).into_response())
        };
    }
    if principal.kind == KeyKind::Machine
        && let Err(refused) =
            crate::isolation::admit(&config.pool, &principal.ctx, request.method(), &path).await
    {
        return Ok(refused.into_response());
    }
    let Some(bound) = principal.bound else {
        return Ok(next.run(request).await);
    };
    let allowed = match worker_route(request.method(), &path) {
        WorkerRoute::Denied => false,
        WorkerRoute::Open => true,
        WorkerRoute::Session(id) => {
            id == bound
                || session_descends_from(&config.pool, id, &bound).await.map_err(|e| {
                    tracing::warn!("worker session lineage lookup failed: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?
        }
    };
    if !allowed {
        return Err(StatusCode::FORBIDDEN);
    }
    request.extensions_mut().insert(BoundSession(bound));
    Ok(next.run(request).await)
}

/// `CCTUI_ADMIN_TOKENS`, comma-separated, blanks dropped.
#[must_use]
pub fn parse_admin_tokens(raw: &str) -> Vec<String> {
    raw.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

struct AdminTokens {
    tokens: Vec<String>,
    hashes: Vec<String>,
}

impl AdminTokens {
    fn new(tokens: Vec<String>) -> Self {
        let hashes = tokens.iter().map(|t| sha256_hex(t)).collect();
        Self { tokens, hashes }
    }
}

/// `code` of the 401 for an admin token that left `CCTUI_ADMIN_TOKENS`.
pub const DROPPED_ADMIN_CODE: &str = "admin_token_dropped";

#[derive(Clone)]
pub struct AuthConfig {
    admin: Arc<RwLock<Arc<AdminTokens>>>,
    /// Hashes of admin tokens this database knows from an earlier `CCTUI_ADMIN_TOKENS`.
    dropped_admins: Arc<RwLock<HashSet<String>>>,
    pub pool: PgPool,
    cache: Arc<Mutex<HashMap<String, CacheEntry>>>,
    /// Bumped by every purge so a lookup that raced it doesn't re-cache the
    /// pre-revoke answer.
    epoch: Arc<AtomicU64>,
    peers: Arc<OnceLock<Arc<dyn PurgeRelay>>>,
    misses: Arc<MissCache>,
    failures: Arc<crate::peer_limits::Limiter>,
    trusted_hops: usize,
    /// Shared by the clones: known only once the relying party is built.
    asks_for_passkeys: Arc<AtomicBool>,
    lookups: Arc<AtomicU64>,
    db_lookups: Arc<AtomicU64>,
}

impl AuthConfig {
    #[must_use]
    pub fn new(admin_tokens: Vec<String>, pool: PgPool) -> Self {
        let misses = Arc::new(Mutex::new(HashMap::new()));
        let mut caches = MISS_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        caches.retain(|cache| cache.strong_count() > 0);
        caches.push(Arc::downgrade(&misses));
        drop(caches);
        Self {
            admin: Arc::new(RwLock::new(Arc::new(AdminTokens::new(admin_tokens)))),
            dropped_admins: Arc::default(),
            pool,
            cache: Arc::new(Mutex::new(HashMap::new())),
            epoch: Arc::new(AtomicU64::new(0)),
            peers: Arc::new(OnceLock::new()),
            misses,
            failures: Arc::default(),
            trusted_hops: 0,
            asks_for_passkeys: Arc::default(),
            lookups: Arc::default(),
            db_lookups: Arc::default(),
        }
    }

    /// How many proxies sit in front of this server, to find the caller the
    /// failure throttle charges (`CCTUI_TRUSTED_PROXY_HOPS`).
    #[must_use]
    pub const fn with_trusted_proxy_hops(mut self, hops: usize) -> Self {
        self.trusted_hops = hops;
        self
    }

    /// This server can verify passkeys, so [`crate::step_up`] applies.
    pub fn ask_for_passkeys(&self) {
        self.asks_for_passkeys.store(true, Ordering::Relaxed);
    }

    #[must_use]
    pub fn asks_for_passkeys(&self) -> bool {
        self.asks_for_passkeys.load(Ordering::Relaxed)
    }

    fn admin(&self) -> Arc<AdminTokens> {
        Arc::clone(&self.admin.read().unwrap_or_else(PoisonError::into_inner))
    }

    fn is_env_admin(&self, hash: &str) -> bool {
        self.admin().hashes.iter().any(|h| h == hash)
    }

    /// Replaces the env admin tokens. The new set authenticates from the swap
    /// on (seeded on first use if seeding here fails); tokens no longer in it
    /// are revoked and purged afterwards, so one of the two always works.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn set_admin_tokens(&self, tokens: Vec<String>) {
        let next = Arc::new(AdminTokens::new(tokens));
        let previous = std::mem::replace(
            &mut *self.admin.write().unwrap_or_else(PoisonError::into_inner),
            Arc::clone(&next),
        );
        let retired: Vec<String> =
            previous.hashes.iter().filter(|h| !next.hashes.contains(h)).cloned().collect();
        self.seed_admin().await;
        if !retired.is_empty() {
            self.retire_env_admin(&retired).await;
        }
        self.tell_dropped_admins().await;
    }

    /// Say at the start which admin tokens stopped working, as their owner would
    /// otherwise learn it from a script that fails. Best-effort.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn tell_dropped_admins(&self) {
        let known: Vec<(String, Option<i64>)> = match sqlx::query_as(
            "SELECT key_hash, (extract(epoch FROM now() - last_used_at) / 86400)::bigint \
             FROM auth_keys WHERE user_id = $1 AND kind = $2 AND key_hash <> ALL($3)",
        )
        .bind(Uuid::nil())
        .bind(crate::key_authority::ENV_ADMIN_KIND)
        .bind(&self.admin().hashes)
        .fetch_all(&self.pool)
        .await
        {
            Ok(known) => known,
            Err(e) => {
                tracing::warn!("reading the admin tokens of earlier configurations failed: {e}");
                return;
            }
        };
        let used: Vec<i64> =
            known.iter().filter_map(|(_, days)| *days).filter(|d| *d < 90).collect();
        if let Some(last_used_days_ago) = used.iter().min() {
            tracing::warn!(
                count = used.len(),
                last_used_days_ago,
                "{} admin token(s) used in the last 90 days are not in CCTUI_ADMIN_TOKENS any \
                 more and are refused. If a script still uses one, add it there again or give \
                 the script a key of its own",
                used.len()
            );
        }
        *self.dropped_admins.write().unwrap_or_else(PoisonError::into_inner) =
            known.into_iter().map(|(hash, _)| hash).collect();
    }

    /// The answer to a refused `token`: with the reason when it is an admin token
    /// of an earlier configuration.
    #[must_use]
    pub fn refusal(&self, token: &str) -> Response {
        let dropped = self
            .dropped_admins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&sha256_hex(token));
        if !dropped {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let body = serde_json::json!({
            "error": "this admin token is not in CCTUI_ADMIN_TOKENS any more",
            "code": DROPPED_ADMIN_CODE,
        });
        (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response()
    }

    #[tracing::instrument(target = "otel", skip_all, fields(count = hashes.len()))]
    async fn retire_env_admin(&self, hashes: &[String]) {
        if let Err(e) = sqlx::query(
            "UPDATE auth_keys SET revoked_at = now() \
             WHERE key_hash = ANY($1) AND user_id = $2 AND kind = 'admin' \
             AND revoked_at IS NULL",
        )
        .bind(hashes)
        .bind(Uuid::nil())
        .execute(&self.pool)
        .await
        {
            tracing::warn!("retiring rotated-out env admin tokens failed: {e}");
        }
        for hash in hashes {
            self.purge(hash);
        }
    }

    /// Applies every change of `raw`, a `CCTUI_ADMIN_TOKENS` value, with
    /// [`Self::set_admin_tokens`].
    pub fn follow_admin_tokens(&self, mut raw: tokio::sync::watch::Receiver<Arc<str>>) {
        let auth = self.clone();
        tokio::spawn(async move {
            while raw.changed().await.is_ok() {
                let value = raw.borrow_and_update().clone();
                auth.set_admin_tokens(parse_admin_tokens(&value)).await;
                tracing::info!("CCTUI_ADMIN_TOKENS rotated");
            }
        });
    }

    /// Broadcast every purge to the other replicas. Shared by all clones; a
    /// second call is ignored.
    pub fn set_peers(&self, relay: Arc<dyn PurgeRelay>) {
        let _ = self.peers.set(relay);
    }

    /// Resolve `CCTUI_ADMIN_TOKENS` to a seeded admin **user** with `{admin}` ceiling, and an
    /// `auth_keys` row (with `{admin}` grant) per env token, so the break-glass token is a
    /// real identity — never a `user_id=None` ghost.
    ///
    /// Idempotent: re-run safe on every startup. Best-effort — a transient DB error is
    /// logged, never fatal, because env-token validation also still works through the cheap
    /// env short-circuit in `validate()`.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn seed_admin(&self) {
        let admin = self.admin();
        if admin.tokens.is_empty() {
            return;
        }
        let admin_user_id = Uuid::nil(); // stable, reserved id for the seeded admin
        if let Err(e) = sqlx::query(
            "INSERT INTO users (id, name, key_hash) VALUES ($1, 'admin', $2) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(admin_user_id)
        // A sentinel key_hash that can never match a real sha256 (different
        // length) so the legacy users.key_hash path never resolves to it.
        .bind("seeded-admin-no-legacy-hash")
        .execute(&self.pool)
        .await
        {
            tracing::warn!("seed_admin: create user failed: {e}");
            return;
        }
        for scope in Scope::all() {
            let _ = sqlx::query(
                "INSERT INTO user_acls (user_id, scope) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(admin_user_id)
            .bind(scope.as_str())
            .execute(&self.pool)
            .await;
        }
        for token in &admin.tokens {
            let hash = sha256_hex(token);
            match self.reseed_admin_key(&hash).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!("seed_admin: refreshing env key failed: {e}");
                    continue;
                }
            }
            let key = NewKey {
                user_id: admin_user_id,
                key_hash: &hash,
                key_preview: None,
                label: Some("admin (env)"),
                kind: crate::key_authority::ENV_ADMIN_KIND,
                machine_id: None,
                dispatcher_id: None,
                session_id: None,
                passkey_id: None,
            };
            let grant = crate::key_authority::Grant::bootstrap_admin();
            if let Err(e) = register_key(&self.pool, key, grant).await {
                tracing::warn!("seed_admin: registering env key failed: {e}");
            }
        }
        tracing::info!(count = admin.tokens.len(), "seeded admin user + env keys");
    }

    /// Give an already seeded env admin key every current scope. `false` when it
    /// is not registered yet.
    async fn reseed_admin_key(&self, hash: &str) -> Result<bool, sqlx::Error> {
        let Some(id) = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM auth_keys WHERE key_hash = $1 AND user_id = $2 AND kind = 'admin'",
        )
        .bind(hash)
        .bind(Uuid::nil())
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(false);
        };
        let grant = crate::key_authority::Grant::bootstrap_admin();
        crate::store::acls::grant_key(&self.pool, id, grant.scopes().iter().copied()).await?;
        Ok(true)
    }

    /// Purge a cached entry by its key hash, here and on every peer replica.
    /// Call after revoke/rotate so the change takes effect immediately.
    pub fn purge(&self, key_hash: &str) {
        self.purge_everywhere(CachePurge::Key { key_hash: key_hash.to_owned() });
    }

    /// Drop the entire cache, here and on every peer replica. Used after an
    /// ACL edit or a user-wide revoke, since cached hashes aren't indexed by
    /// key or user.
    pub fn purge_all(&self) {
        self.purge_everywhere(CachePurge::All);
    }

    /// Drop a session's cached tool-guard lookup, here and on every peer
    /// replica, after its bypass is toggled.
    pub fn purge_tool_guard_session(&self, session_id: &str) {
        self.purge_everywhere(CachePurge::ToolGuardSession { session_id: session_id.to_owned() });
    }

    /// Drop an account's cached tool policy, here and on every peer replica,
    /// after an edit.
    pub fn purge_tool_policy(&self, account_id: Uuid) {
        self.purge_everywhere(CachePurge::ToolPolicy { account_id });
    }

    fn purge_everywhere(&self, purge: CachePurge) {
        self.purge_local(&purge);
        if let Some(peers) = self.peers.get() {
            peers.relay(purge);
        }
    }

    /// Apply a purge to this replica only; the receiving end of a peer relay.
    pub fn purge_local(&self, purge: &CachePurge) {
        match purge {
            CachePurge::ToolGuardSession { .. } | CachePurge::ToolPolicy { .. } => {
                if let Some(purge_tool_guard) = TOOL_GUARD_PURGE.get() {
                    purge_tool_guard(purge);
                }
                return;
            }
            CachePurge::Key { .. } | CachePurge::All => {}
        }
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let mut misses = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(mut cache) = self.cache.lock() {
            match purge {
                CachePurge::Key { key_hash } => {
                    cache.remove(key_hash);
                    misses.remove(key_hash);
                }
                CachePurge::All => {
                    cache.clear();
                    misses.clear();
                }
                CachePurge::ToolGuardSession { .. } | CachePurge::ToolPolicy { .. } => {}
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn cache_get(&self, hash: &str) -> Option<AuthContext> {
        self.cache_entry(hash).map(|entry| entry.principal.ctx)
    }

    fn cache_entry(&self, hash: &str) -> Option<CacheEntry> {
        let mut cache = self.cache.lock().ok()?;
        if let Some(entry) = cache.get(hash).cloned() {
            if entry.expires > Instant::now() {
                return Some(entry);
            }
            cache.remove(hash);
        }
        None
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_cache(&self, hash: &str, ctx: AuthContext) {
        let kind = KeyKind::inferred(&ctx);
        self.seed_principal(hash, Principal { ctx, bound: None, kind });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_principal(&self, hash: &str, principal: Principal) {
        self.cache_put(hash.to_owned(), principal.into(), self.epoch.load(Ordering::SeqCst));
    }

    /// Make `hash` resolve as the database refusing it: not found, revoked,
    /// expired or disabled.
    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_denial(&self, hash: &str) {
        self.purge_local(&CachePurge::Key { key_hash: hash.to_owned() });
        self.miss_put(hash, self.epoch.load(Ordering::SeqCst));
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn is_cached(&self, hash: &str) -> bool {
        self.cache_get(hash).is_some()
    }

    fn missed(&self, hash: &str) -> bool {
        let mut misses = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
        let epoch = self.epoch.load(Ordering::SeqCst);
        match misses.get(hash) {
            Some(miss) if miss.expires > Instant::now() && miss.epoch == epoch => true,
            Some(_) => {
                misses.remove(hash);
                false
            }
            None => false,
        }
    }

    /// Remember a miss unless a purge landed since `epoch` was read.
    fn miss_put(&self, hash: &str, epoch: u64) {
        let mut misses = self.misses.lock().unwrap_or_else(PoisonError::into_inner);
        if self.epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        let now = Instant::now();
        if misses.len() >= MISS_CAP {
            misses.retain(|_, miss| miss.expires > now && miss.epoch == epoch);
            if misses.len() >= MISS_CAP {
                misses.clear();
            }
        }
        misses.insert(hash.to_owned(), Miss { expires: now + MISS_TTL, epoch });
    }

    /// Calls of [`Self::validate_principal`] and its variants.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn lookups(&self) -> u64 {
        self.lookups.load(Ordering::Relaxed)
    }

    /// Lookups that reached the database.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn db_lookups(&self) -> u64 {
        self.db_lookups.load(Ordering::Relaxed)
    }

    /// Cache `lookup` unless a purge landed since `epoch` was read, no longer
    /// than its key has left to live.
    fn cache_put(&self, hash: String, lookup: Lookup, epoch: u64) {
        let Lookup { principal, deadline } = lookup;
        let now = Instant::now();
        if let Ok(mut cache) = self.cache.lock()
            && self.epoch.load(Ordering::SeqCst) == epoch
            && deadline.is_none_or(|deadline| deadline > now)
        {
            let expires = cache_expiry(now, deadline);
            cache.insert(hash, CacheEntry { principal, expires });
        }
    }

    /// Load the effective scopes for a (`key_id`, `user_id`) pair = `key_acls` ∩ `user_acls`.
    ///
    /// Re-intersected on every (cache-miss) auth so a demotion of the user's ceiling
    /// immediately limits the key (the drift-killer).
    async fn effective_scopes(
        &self,
        key_id: Uuid,
        user_id: Uuid,
    ) -> Result<BTreeSet<Scope>, sqlx::Error> {
        let grant = crate::store::acls::key_grant(&self.pool, key_id).await?;
        let ceiling = crate::store::acls::user_ceiling(&self.pool, user_id).await?;
        Ok(grant.intersection(&ceiling).copied().collect())
    }

    pub async fn validate(&self, token: &str) -> Option<AuthContext> {
        self.validate_principal(token).await.map(|p| p.ctx)
    }

    /// [`Self::validate`], plus the session a dispatched worker's key is bound to.
    pub async fn validate_bound(&self, token: &str) -> Option<(AuthContext, Option<String>)> {
        self.validate_principal(token).await.map(|p| (p.ctx, p.bound))
    }

    /// [`Self::validate`], plus the credential's kind and bound session.
    pub async fn validate_principal(&self, token: &str) -> Option<Principal> {
        self.principal_for(token, &sha256_hex(token)).await.0
    }

    /// [`Self::validate_principal`] charged to `caller`: a lookup that reaches
    /// the database and fails counts against [`AUTH_FAILURES_PER_MIN`], and a
    /// caller who spent it gets `429` instead of the next one. Cache answers are
    /// free, so a browser holding a revoked cookie is not throttled by its own
    /// page loads.
    async fn validate_for(
        &self,
        token: &str,
        caller: &str,
    ) -> Result<Option<Principal>, StatusCode> {
        let hash = sha256_hex(token);
        if self.needs_lookup(token, &hash) && self.failures_saturated(caller) {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let (principal, queried) = self.principal_for(token, &hash).await;
        if queried && principal.is_none() {
            self.record_failure(caller);
        }
        Ok(principal)
    }

    fn needs_lookup(&self, token: &str, hash: &str) -> bool {
        self.cache_entry(hash).is_none()
            && (self.is_env_admin(hash) || (token.starts_with(TOKEN_PREFIX) && !self.missed(hash)))
    }

    fn failures_saturated(&self, caller: &str) -> bool {
        self.failures.saturated(caller, AUTH_FAILURES_PER_MIN, Instant::now())
    }

    fn record_failure(&self, caller: &str) {
        self.failures.admit(caller, AUTH_FAILURES_PER_MIN, Instant::now());
    }

    /// The principal, and whether finding out reached the database.
    async fn principal_for(&self, token: &str, hash: &str) -> (Option<Principal>, bool) {
        let (found, queried) = self.lookup(token, hash).await;
        let principal = found.unwrap_or_else(|e| {
            tracing::warn!("auth lookup failed: {e}");
            // Only here is revocation state unknowable, so only here may an env
            // admin token break the glass.
            self.is_env_admin(hash).then(|| {
                let ctx = AuthContext {
                    user_id: Uuid::nil(),
                    key_id: Uuid::nil(),
                    machine_id: None,
                    scopes: Scope::all().into_iter().collect(),
                    expires_at: None,
                };
                Principal { ctx, bound: None, kind: KeyKind::Human }
            })
        });
        (principal, queried)
    }

    /// [`Self::validate_principal`] for an open socket's re-check: a lookup
    /// error is returned rather than refused, and never breaks the glass.
    pub async fn recheck(&self, token: &str) -> Result<Option<Principal>, sqlx::Error> {
        self.lookup(token, &sha256_hex(token)).await.0
    }

    /// The principal or the lookup error, and whether finding out reached the database.
    async fn lookup(
        &self,
        token: &str,
        hash: &str,
    ) -> (Result<Option<Principal>, sqlx::Error>, bool) {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        if let Some(entry) = self.cache_entry(hash) {
            return (Ok(Some(entry.principal)), false);
        }
        let env_admin = self.is_env_admin(hash);
        if !env_admin && (!token.starts_with(TOKEN_PREFIX) || self.missed(hash)) {
            return (Ok(None), false);
        }

        let epoch = self.epoch.load(Ordering::SeqCst);
        self.db_lookups.fetch_add(1, Ordering::Relaxed);
        let mut resolved = self.resolve(hash).await;
        if matches!(resolved, Ok(None)) && env_admin {
            resolved = self.reseed_env_admin(hash).await;
        }
        let found = resolved.map(|resolved| {
            if let Some(lookup) = resolved.filter(|lookup| lookup.live(Instant::now())) {
                let principal = lookup.principal.clone();
                self.cache_put(hash.to_owned(), lookup, epoch);
                Some(principal)
            } else {
                if !env_admin {
                    self.miss_put(hash, epoch);
                }
                None
            }
        });
        (found, true)
    }

    /// An env admin token with no `auth_keys` row at all was never seeded (DB
    /// unavailable at startup): seed it and retry. A revoked row is final.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn reseed_env_admin(&self, hash: &str) -> Result<Option<Lookup>, sqlx::Error> {
        let seeded: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth_keys WHERE key_hash = $1)")
                .bind(hash)
                .fetch_one(&self.pool)
                .await?;
        if seeded {
            return Ok(None);
        }
        self.seed_admin().await;
        self.resolve(hash).await
    }

    /// The unified `auth_keys` table first, then the legacy tables.
    ///
    /// A hash with an `auth_keys` row in any state never falls back to the
    /// legacy tables, so a revoked or expired key stays dead.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn resolve(&self, hash: &str) -> Result<Option<Lookup>, sqlx::Error> {
        if let Some(resolved) = self.validate_api_key(hash).await? {
            return Ok(Some(resolved));
        }
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM auth_keys WHERE key_hash = $1)")
                .bind(hash)
                .fetch_one(&self.pool)
                .await?;
        if known {
            return Ok(None);
        }
        self.validate_legacy(hash).await
    }

    /// Resolve a token hash against the unified `auth_keys` table, gating on the owning user
    /// being live (revoked/disabled cascades), the key itself being live (not
    /// revoked/expired), and a worker key's dispatcher still authenticating.
    /// A worker key ends no later than its issuer's key and its dispatcher's key.
    ///
    /// Scopes = `key_acls` ∩ `user_acls`, narrowed to [`worker_key_scopes`] for a
    /// session-bound worker key. An env admin's row counts only while its token
    /// is configured.
    async fn validate_api_key(&self, hash: &str) -> Result<Option<Lookup>, sqlx::Error> {
        #[derive(sqlx::FromRow)]
        struct KeyRow {
            id: Uuid,
            user_id: Uuid,
            machine_id: Option<Uuid>,
            bound: Option<String>,
            kind: String,
            label: Option<String>,
            dispatcher: bool,
            expires_in: Option<f64>,
            expires_at: Option<chrono::DateTime<chrono::Utc>>,
            issuer_key_id: Option<Uuid>,
        }
        let asked = Instant::now();
        let row = sqlx::query_as::<_, KeyRow>(concat!(
            "SELECT k.id, k.user_id, k.machine_id, k.issuer_key_id, \
             CASE WHEN k.kind = 'ephemeral' THEN k.session_id END AS bound, \
             k.kind, k.label, k.dispatcher_id IS NOT NULL AS dispatcher, \
             EXTRACT(EPOCH FROM e.ends - now())::float8 AS expires_in, e.ends AS expires_at \
             FROM auth_keys k \
             JOIN users u ON u.id = k.user_id \
             CROSS JOIN LATERAL (SELECT LEAST(k.expires_at, \
                 (SELECT ik.expires_at FROM auth_keys ik WHERE ik.id = k.issuer_key_id), \
                 (SELECT min(dk.expires_at) FROM dispatchers d \
                  JOIN auth_keys dk ON dk.key_hash = d.key_hash \
                  WHERE d.id = k.worker_dispatcher_id)) AS ends) e \
             WHERE k.key_hash = $1 AND ",
            crate::live_key_sql!(),
        ))
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?;
        let Some(KeyRow {
            id: key_id,
            user_id,
            machine_id,
            bound,
            kind,
            label,
            dispatcher,
            expires_in,
            expires_at,
            issuer_key_id,
        }) = row
        else {
            return Ok(None);
        };
        // A restart has no previous token list to retire from: a row left by a
        // token no longer configured is refused here.
        if kind == crate::key_authority::ENV_ADMIN_KIND
            && user_id.is_nil()
            && !self.is_env_admin(hash)
        {
            return Ok(None);
        }
        #[cfg(test)]
        if let Ok(pause) = SLOW_GRANTS.try_with(|pause| *pause) {
            tokio::time::sleep(pause).await;
        }
        let held = if kind == CLIENT_KIND {
            client_key_scopes(crate::store::acls::user_ceiling(&self.pool, user_id).await?)
        } else {
            self.effective_scopes(key_id, user_id).await?
        };
        let kind =
            match KeyKind::classify(&kind, label.as_deref(), machine_id.is_some(), dispatcher) {
                Some(kind) => kind,
                None => match client_keys::grant(&self.pool, key_id).await? {
                    // A machine id would make it pass for that machine's key.
                    Some(grant) if machine_id.is_none() => KeyKind::Client(grant),
                    _ => return Ok(None),
                },
            };
        let mut scopes = credential_ceiling(&kind, held);
        if let Some(issuer) = issuer_key_id {
            let issuer = crate::store::acls::key_grant(&self.pool, issuer).await?;
            scopes.retain(|scope| issuer.contains(scope));
        }
        if bound.is_some() {
            scopes = worker_key_scopes(&scopes);
        }
        self.touch_key(key_id);
        let ctx = AuthContext { user_id, key_id, machine_id, scopes, expires_at };
        Ok(Some(Lookup {
            principal: Principal { ctx, bound, kind },
            deadline: expires_in.map(|secs| deadline(asked, secs)),
        }))
    }

    /// Legacy resolution (`machines.key_hash`, `users.key_hash`, `user_tokens`).
    ///
    /// Synthesizes a key identity from the legacy row and scopes from the owner's ceiling so
    /// a not-yet-backfilled token behaves identically.
    async fn validate_legacy(&self, hash: &str) -> Result<Option<Lookup>, sqlx::Error> {
        type TokenRow =
            (Uuid, Uuid, Option<String>, Option<f64>, Option<chrono::DateTime<chrono::Utc>>);
        // Machine key.
        let row: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT m.id, m.user_id FROM machines m \
             JOIN users u ON u.id = m.user_id \
             WHERE m.key_hash = $1 AND m.revoked_at IS NULL AND m.kind <> 'dispatch' \
             AND u.revoked_at IS NULL AND u.disabled_at IS NULL",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((machine_id, user_id)) = row {
            let ceiling = crate::store::acls::user_ceiling(&self.pool, user_id).await?;
            let scopes = credential_ceiling(&KeyKind::Machine, ceiling);
            let ctx = AuthContext {
                user_id,
                key_id: machine_id,
                machine_id: Some(machine_id),
                scopes,
                expires_at: None,
            };
            return Ok(Some(Principal { ctx, bound: None, kind: KeyKind::Machine }.into()));
        }

        // Legacy users.key_hash.
        let row: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM users \
             WHERE key_hash = $1 AND revoked_at IS NULL AND disabled_at IS NULL",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((user_id,)) = row {
            let scopes = crate::store::acls::user_ceiling(&self.pool, user_id).await?;
            let ctx = AuthContext {
                user_id,
                key_id: user_id,
                machine_id: None,
                scopes,
                expires_at: None,
            };
            return Ok(Some(Principal { ctx, bound: None, kind: KeyKind::Human }.into()));
        }

        // user_tokens.
        let asked = Instant::now();
        let row: Option<TokenRow> = sqlx::query_as(
            "SELECT t.id, t.user_id, t.label, \
             EXTRACT(EPOCH FROM t.expires_at - now())::float8, t.expires_at \
             FROM user_tokens t \
             JOIN users u ON u.id = t.user_id \
             WHERE t.token_hash = $1 \
             AND t.revoked_at IS NULL \
             AND (t.expires_at IS NULL OR t.expires_at > now()) \
             AND u.revoked_at IS NULL AND u.disabled_at IS NULL",
        )
        .bind(hash)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((token_id, user_id, label, expires_in, expires_at)) = row {
            let kind = plugin_of_label(label.as_deref())
                .map_or(KeyKind::Human, |id| KeyKind::Plugin(id.to_owned()));
            let ceiling = crate::store::acls::user_ceiling(&self.pool, user_id).await?;
            let scopes = if kind.is_human() { ceiling } else { worker_key_scopes(&ceiling) };
            let ctx =
                AuthContext { user_id, key_id: token_id, machine_id: None, scopes, expires_at };
            let principal = Principal { ctx, bound: None, kind };
            return Ok(Some(Lookup {
                principal,
                deadline: expires_in.map(|secs| deadline(asked, secs)),
            }));
        }

        Ok(None)
    }

    /// Coarse to the minute so a chatty client is one write, not one per request.
    fn touch_key(&self, key_id: Uuid) {
        let pool = self.pool.clone();
        tokio::spawn(async move {
            let _ = sqlx::query(
                "UPDATE auth_keys SET last_used_at = now() \
                 WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
            )
            .bind(key_id)
            .execute(&pool)
            .await;
        });
    }
}

/// What a client key may do of its owner's `ceiling`.
///
/// It comes with the kind and is never read from `key_acls`, where such a key
/// has no rows: a server that does not know the kind yet, as in a rollback,
/// takes it for a person's key without any scope.
#[must_use]
pub fn client_key_scopes(mut ceiling: BTreeSet<Scope>) -> BTreeSet<Scope> {
    ceiling.retain(|s| matches!(s, Scope::Read | Scope::Spawn));
    ceiling
}

/// The scopes a credential of `kind` may hold.
///
/// `admin` and `enroll` are for people only: a machine, dispatcher, worker or
/// plugin key never carries them, even when its owner does. A plugin key only
/// reads.
#[must_use]
pub fn credential_ceiling(kind: &KeyKind, mut scopes: BTreeSet<Scope>) -> BTreeSet<Scope> {
    match kind {
        KeyKind::Human => scopes,
        KeyKind::Plugin(_) => worker_key_scopes(&scopes),
        KeyKind::Client(_) => client_key_scopes(scopes),
        KeyKind::Machine | KeyKind::Dispatcher | KeyKind::Worker => {
            scopes.remove(&Scope::Admin);
            scopes.remove(&Scope::Enroll);
            scopes
        }
    }
}

/// What `user_id`'s key `key_id` was granted, narrowed by its kind and issuer
/// as authentication narrows it, whether or not it still authenticates; `None`
/// once its row is gone.
pub async fn granted_scopes(
    pool: &PgPool,
    user_id: Uuid,
    key_id: Uuid,
) -> Result<Option<BTreeSet<Scope>>, sqlx::Error> {
    #[derive(sqlx::FromRow)]
    struct Granted {
        kind: String,
        label: Option<String>,
        machine: bool,
        dispatcher: bool,
        issuer: Option<Uuid>,
    }
    let row: Option<Granted> = sqlx::query_as(
        "SELECT kind, label, machine_id IS NOT NULL AS machine, \
         dispatcher_id IS NOT NULL AS dispatcher, issuer_key_id AS issuer \
         FROM auth_keys WHERE id = $1 AND user_id = $2",
    )
    .bind(key_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some(Granted { kind, label, machine, dispatcher, issuer }) = row else { return Ok(None) };
    let Some(kind) = KeyKind::classify(&kind, label.as_deref(), machine, dispatcher) else {
        return Ok(Some(BTreeSet::new()));
    };
    let mut scopes = credential_ceiling(&kind, crate::store::acls::key_grant(pool, key_id).await?);
    if let Some(issuer) = issuer {
        let issuer = crate::store::acls::key_grant(pool, issuer).await?;
        scopes.retain(|scope| issuer.contains(scope));
    }
    if kind == KeyKind::Worker {
        scopes = worker_key_scopes(&scopes);
    }
    Ok(Some(scopes))
}

/// SQL true when the `auth_keys k` row joined to its owner `users u` still
/// authenticates. Shared by every check of a presented key.
#[macro_export]
macro_rules! live_key_sql {
    () => {
        "k.revoked_at IS NULL \
         AND (k.expires_at IS NULL OR k.expires_at > now()) \
         AND u.revoked_at IS NULL AND u.disabled_at IS NULL \
         AND (k.worker_dispatcher_id IS NULL OR EXISTS ( \
             SELECT 1 FROM dispatchers d JOIN users o ON o.id = d.user_id \
             WHERE d.id = k.worker_dispatcher_id \
             AND d.revoked_at IS NULL AND d.deleted_at IS NULL \
             AND o.revoked_at IS NULL AND o.disabled_at IS NULL \
             AND NOT EXISTS (SELECT 1 FROM auth_keys dk WHERE dk.key_hash = d.key_hash \
                 AND (dk.revoked_at IS NOT NULL OR dk.expires_at <= now())))) \
         AND (k.issuer_key_id IS NULL OR EXISTS ( \
             SELECT 1 FROM auth_keys ik WHERE ik.id = k.issuer_key_id \
             AND ik.revoked_at IS NULL AND (ik.expires_at IS NULL OR ik.expires_at > now()))) \
         AND (k.kind = 'ephemeral' OR k.machine_id IS NULL OR NOT EXISTS ( \
             SELECT 1 FROM machines dm WHERE dm.id = k.machine_id AND dm.kind = 'dispatch'))"
    };
}

/// A key to insert into `auth_keys`, minus its [`Grant`](crate::key_authority::Grant).
pub struct NewKey<'a> {
    pub user_id: Uuid,
    pub key_hash: &'a str,
    pub key_preview: Option<&'a str>,
    pub label: Option<&'a str>,
    pub kind: &'a str,
    pub machine_id: Option<Uuid>,
    pub dispatcher_id: Option<Uuid>,
    /// A dispatched worker's session, for an `ephemeral` key.
    pub session_id: Option<&'a str>,
    pub passkey_id: Option<Uuid>,
}

/// Register a freshly-minted key and its grant. Returns the key id; a hash
/// that is already registered is an error, never merged into the existing key.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %key.user_id, machine_id = ?key.machine_id)
)]
pub async fn register_key<'c>(
    exec: impl sqlx::Acquire<'c, Database = sqlx::Postgres>,
    key: NewKey<'_>,
    grant: crate::key_authority::Grant,
) -> Result<Uuid, sqlx::Error> {
    let mut tx = exec.begin().await?;
    let key_id: Option<(Uuid,)> = sqlx::query_as(
        "INSERT INTO auth_keys \
           (user_id, key_hash, key_preview, label, kind, machine_id, dispatcher_id, expires_at, \
            passkey_id, session_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (key_hash) DO NOTHING \
         RETURNING id",
    )
    .bind(key.user_id)
    .bind(key.key_hash)
    .bind(key.key_preview)
    .bind(key.label)
    .bind(key.kind)
    .bind(key.machine_id)
    .bind(key.dispatcher_id)
    .bind(grant.expires_at())
    .bind(key.passkey_id)
    .bind(key.session_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (key_id,) = key_id.ok_or_else(|| {
        sqlx::Error::InvalidArgument("this key hash is already registered".to_owned())
    })?;
    crate::store::acls::grant_key(&mut *tx, key_id, grant.scopes().iter().copied()).await?;
    tx.commit().await?;
    forget_miss(key.key_hash);
    Ok(key_id)
}

/// Whether the credential behind `ctx` belongs to a person rather than a
/// machine or dispatcher. Only a human credential may mint human tokens.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %ctx.user_id, key_id = %ctx.key_id)
)]
pub async fn is_human_credential(pool: &PgPool, ctx: &AuthContext) -> Result<bool, sqlx::Error> {
    if ctx.machine_id.is_some() {
        return Ok(false);
    }
    let non_human: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM auth_keys WHERE id = $1 \
           AND (dispatcher_id IS NOT NULL OR machine_id IS NOT NULL \
                OR kind IN ('dispatcher', 'machine', 'ephemeral', 'plugin', 'client')))",
    )
    .bind(ctx.key_id)
    .fetch_one(pool)
    .await?;
    Ok(!non_human)
}

pub async fn auth_middleware(request: Request, next: Next) -> Result<Response, StatusCode> {
    let auth_config = request
        .extensions()
        .get::<AuthConfig>()
        .cloned()
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;

    // Resolve the credential from the `Authorization: Bearer` header (API /
    // daemon / TUI clients) or, failing that, the `HttpOnly` auth cookie set by
    // `/api/v1/auth/login` for browser clients. Both prove the same
    // token; the cookie keeps it out of URLs and JS-readable storage.
    let token = bearer_or_cookie(request.headers()).ok_or(StatusCode::UNAUTHORIZED)?;

    let mut request = request;
    let principal = match request.extensions_mut().remove::<Resolved>() {
        Some(Resolved(principal)) => principal,
        None => auth_config.validate_principal(&token).await,
    };
    let Some(principal) = principal else { return Ok(auth_config.refusal(&token)) };

    request.extensions_mut().insert(principal.ctx);
    request.extensions_mut().insert(principal.kind);
    Ok(next.run(request).await)
}

/// Name of the `HttpOnly` cookie that carries the user/admin token for browser clients.
///
/// Browsers send it automatically on same-origin requests and WS upgrades, so the token never
/// appears in a URL or in `localStorage`.
pub const AUTH_COOKIE: &str = "cctui_auth";

/// Pull the auth token from the `Cookie` header, if the `cctui_auth` cookie is
/// present. Tolerates the usual `a=1; b=2` cookie-pair formatting.
#[must_use]
pub fn token_from_cookies(headers: &http::HeaderMap) -> Option<String> {
    let raw = headers.get(http::header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|pair| {
        let (k, v) = pair.trim().split_once('=')?;
        (k.trim() == AUTH_COOKIE).then(|| v.trim().to_string())
    })
}

/// Resolve a credential from the `Authorization: Bearer` header, falling back to the auth
/// cookie.
///
/// The single token-extraction path shared by `auth_middleware` and the WS upgrade so the two
/// transports never diverge.
#[must_use]
pub fn bearer_or_cookie(headers: &http::HeaderMap) -> Option<String> {
    bearer(headers).map(str::to_string).or_else(|| token_from_cookies(headers))
}

/// The token of an `Authorization: Bearer` header.
#[must_use]
pub fn bearer(headers: &http::HeaderMap) -> Option<&str> {
    headers.get(http::header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

/// Whether the request reached us over TLS, so the `Secure` cookie attribute is safe to set.
///
/// We sit behind a TLS-terminating proxy in prod, so trust `x-forwarded-proto`; absent (local
/// http dev) we omit `Secure` so the cookie still works.
#[must_use]
pub fn request_is_https(headers: &http::HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"))
}

/// `Set-Cookie` value that stores `token` in the `HttpOnly` auth cookie.
#[must_use]
pub fn set_auth_cookie(token: &str, https: bool) -> String {
    // 1 year; the token is long-lived and revocation is server-side.
    let v = format!("{AUTH_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000");
    if https { format!("{v}; Secure") } else { v }
}

/// `Set-Cookie` value that immediately expires the auth cookie (logout).
#[must_use]
pub fn clear_auth_cookie(https: bool) -> String {
    let v = format!("{AUTH_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if https { format!("{v}; Secure") } else { v }
}

/// Generate a new secret. 64 hex chars = 256 bits of entropy.
#[must_use]
pub fn mint_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

#[must_use]
pub fn user_token(secret: &str) -> String {
    format!("cctui_u_{secret}")
}

#[must_use]
pub fn machine_token(secret: &str) -> String {
    format!("cctui_m_{secret}")
}

#[must_use]
pub fn sha256_hex(input: &str) -> String {
    cctui_proto::util::sha256_hex(input.as_bytes())
}

/// A non-secret, recognisable fragment of a token for display in the admin UI.
///
/// Keeps the typed prefix (`cctui_u_`) plus a few leading and trailing chars so an operator
/// can tell tokens apart, while the bulk of the 256-bit secret stays hidden —
/// `cctui_u_ab1234…ef34`.
#[must_use]
pub fn token_preview(token: &str) -> String {
    if token.len() <= 16 {
        return "•".repeat(token.len().saturating_sub(4))
            + token.get(token.len().saturating_sub(4)..).unwrap_or("");
    }
    format!("{}…{}", &token[..14], &token[token.len() - 4..])
}

/// Close code a socket gets when the credential it was admitted with is revoked,
/// expired, disabled or re-scoped.
pub const CREDENTIAL_LAPSED_CODE: u16 = 1008;
pub const CREDENTIAL_LAPSED_REASON: &str = "credential revoked or changed";

/// Where a socket's credential stands on a re-check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Holds,
    /// Definitely gone: not found, revoked, expired, disabled, or re-scoped.
    Lapsed,
    /// The lookup failed; ask again on the next tick.
    Unknown,
}

impl Standing {
    /// Holds when `resolved` is `admitted`, lapsed when it is anything else.
    pub fn of<T: PartialEq, E>(resolved: Result<Option<T>, E>, admitted: &T) -> Self {
        match resolved {
            Ok(Some(now)) if now == *admitted => Self::Holds,
            Ok(_) => Self::Lapsed,
            Err(_) => Self::Unknown,
        }
    }
}

/// A check that the credential a socket authenticated with at upgrade still holds.
pub trait CredentialCheck: Send + Sync + 'static {
    fn standing(&self) -> impl std::future::Future<Output = Standing> + Send;
}

/// A key or cookie a socket was admitted with: it holds while it still resolves,
/// through the cached validation path, to the same user and scopes.
#[derive(Clone)]
pub struct SocketCredential {
    auth: AuthConfig,
    token: String,
    user_id: Uuid,
    scopes: BTreeSet<Scope>,
}

impl SocketCredential {
    #[must_use]
    pub fn new(auth: AuthConfig, token: String, ctx: &AuthContext) -> Self {
        Self { auth, token, user_id: ctx.user_id, scopes: ctx.scopes.clone() }
    }
}

impl CredentialCheck for SocketCredential {
    async fn standing(&self) -> Standing {
        let resolved = self.auth.recheck(&self.token).await;
        let resolved = resolved.map(|p| p.map(|p| (p.ctx.user_id, p.ctx.scopes)));
        Standing::of(resolved, &(self.user_id, self.scopes.clone()))
    }
}

/// The keepalive of a socket that authenticated once, at upgrade. Its ticks are
/// when the credential is checked again.
pub struct Keepalive<C> {
    ticks: tokio::time::Interval,
    credential: C,
    lapsed: tokio::sync::watch::Sender<bool>,
    /// The last re-check failed to reach an answer, so the next failure is not logged.
    unknown: bool,
}

impl<C: CredentialCheck> Keepalive<C> {
    /// A keepalive ticking every `period`, first one `period` from now, and the
    /// [`Lapse`] its socket's reader ends on.
    #[must_use]
    pub fn new(period: Duration, credential: C) -> (Self, Lapse) {
        let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let (lapsed, rx) = tokio::sync::watch::channel(false);
        (Self { ticks, credential, lapsed, unknown: false }, Lapse(rx))
    }

    /// The next tick. Cancel-safe, so it can sit in a `select!` beside the
    /// socket's frames; run [`Self::close_if_lapsed`] in the branch body.
    pub async fn tick(&mut self) {
        self.ticks.tick().await;
    }

    /// Check the credential. If it definitely lapsed, send the close frame,
    /// fire the [`Lapse`] and return `true`: the writer must stop. A check that
    /// could not reach an answer keeps the socket, logged once per streak.
    pub async fn close_if_lapsed<S>(&mut self, sink: &mut S) -> bool
    where
        S: futures_util::Sink<axum::extract::ws::Message> + Unpin,
    {
        match self.credential.standing().await {
            Standing::Holds => {
                self.unknown = false;
                return false;
            }
            Standing::Unknown => {
                if !std::mem::replace(&mut self.unknown, true) {
                    tracing::warn!("socket credential re-check failed; keeping the socket open");
                }
                return false;
            }
            Standing::Lapsed => {}
        }
        tracing::info!("closing a socket whose credential was revoked or changed");
        let _ = futures_util::SinkExt::send(sink, credential_lapsed_close()).await;
        let _ = self.lapsed.send(true);
        true
    }
}

/// The close frame of a socket whose credential lapsed.
#[must_use]
pub fn credential_lapsed_close() -> axum::extract::ws::Message {
    axum::extract::ws::Message::Close(Some(axum::extract::ws::CloseFrame {
        code: CREDENTIAL_LAPSED_CODE,
        reason: CREDENTIAL_LAPSED_REASON.into(),
    }))
}

/// Fires once the socket's [`Keepalive`] found its credential lapsed.
pub struct Lapse(tokio::sync::watch::Receiver<bool>);

impl Lapse {
    /// Resolves on a lapse; never if the keepalive ended without one.
    pub async fn wait(mut self) {
        if self.0.wait_for(|lapsed| *lapsed).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// A credential that always holds, for sockets under test.
#[cfg(any(test, feature = "test-support"))]
pub struct AlwaysHolds;

#[cfg(any(test, feature = "test-support"))]
impl CredentialCheck for AlwaysHolds {
    async fn standing(&self) -> Standing {
        Standing::Holds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protected_router(config: AuthConfig) -> axum::Router {
        axum::Router::new()
            .route(
                "/dispatch",
                axum::routing::post(
                    |axum::Extension(ctx): axum::Extension<AuthContext>| async move {
                        ctx.requires(Scope::Dispatch)?;
                        Ok::<_, StatusCode>(format!(
                            "{}:{}:{:?}",
                            ctx.user_id, ctx.key_id, ctx.machine_id
                        ))
                    },
                ),
            )
            .layer(axum::middleware::from_fn(auth_middleware))
            .layer(axum::Extension(config))
    }

    #[tokio::test]
    async fn middleware_preserves_identity_and_dispatch_scope() {
        use tower::ServiceExt;

        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let config = AuthConfig::new(Vec::new(), pool);
        let ctx = AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id: Some(Uuid::new_v4()),
            scopes: std::iter::once(Scope::Dispatch).collect(),
            expires_at: None,
        };
        let expected = format!("{}:{}:{:?}", ctx.user_id, ctx.key_id, ctx.machine_id);
        config.seed_cache(&sha256_hex("worker-key"), ctx);
        let response = protected_router(config)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/dispatch")
                    .header("Authorization", "Bearer worker-key")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body.as_ref(), expected.as_bytes());
    }

    #[tokio::test]
    async fn middleware_does_not_promote_read_keys_and_honors_purge() {
        use tower::ServiceExt;

        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let config = AuthConfig::new(Vec::new(), pool);
        let hash = sha256_hex("read-key");
        config.seed_cache(&hash, read_ctx());
        let app = protected_router(config.clone());
        for expected in [StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/dispatch")
                        .header("Cookie", "cctui_auth=read-key")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            config.purge(&hash);
        }
    }

    #[tokio::test]
    async fn migration_grants_spawn_to_dispatch_holders() {
        let name = "migration_grants_spawn_to_dispatch_holders";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let sql = crate::schema::core::MIGRATIONS
            .iter()
            .find(|m| m.name == "spawn_scope")
            .expect("the spawn_scope migration is registered")
            .sql;
        let mut seeded = Vec::new();
        for scopes in [&["read", "dispatch"][..], &["read"], &["read", "spawn", "dispatch"]] {
            let uid = Uuid::new_v4();
            sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
                .bind(uid)
                .bind(format!("spawn-mig-{uid}"))
                .bind(format!("hsm-{uid}"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO user_acls (user_id, scope) SELECT $1, unnest($2::text[])")
                .bind(uid)
                .bind(scopes)
                .execute(&pool)
                .await
                .unwrap();
            let key: Uuid = sqlx::query_scalar(
                "INSERT INTO auth_keys (user_id, key_hash, kind) VALUES ($1, $2, 'user') \
                 RETURNING id",
            )
            .bind(uid)
            .bind(format!("kh-{uid}"))
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO key_acls (key_id, scope) SELECT $1, unnest($2::text[])")
                .bind(key)
                .bind(scopes)
                .execute(&pool)
                .await
                .unwrap();
            seeded.push((uid, key));
        }

        // It reads every user while other tests delete theirs.
        let rerun = async || {
            for _ in 0..50 {
                match sqlx::raw_sql(sql).execute(&pool).await {
                    Err(e)
                        if e.as_database_error()
                            .is_some_and(sqlx::error::DatabaseError::is_foreign_key_violation) =>
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    done => return done.map(drop),
                }
            }
            panic!("a user went away during every one of 50 runs");
        };
        for _ in 0..2 {
            rerun().await.expect("the migration reruns cleanly");
        }

        let both: BTreeSet<Scope> = [Scope::Read, Scope::Spawn, Scope::Dispatch].into();
        let read: BTreeSet<Scope> = [Scope::Read].into();
        for ((uid, key), want) in seeded.iter().zip([&both, &read, &both]) {
            assert_eq!(&crate::store::acls::user_ceiling(&pool, *uid).await.unwrap(), want);
            assert_eq!(&crate::store::acls::key_grant(&pool, *key).await.unwrap(), want);
        }
        for (uid, _) in seeded {
            sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.ok();
        }
    }

    #[test]
    fn scope_roundtrips() {
        for s in Scope::all() {
            assert_eq!(Scope::parse(s.as_str()), Some(s));
        }
        assert_eq!(Scope::parse("nope"), None);
    }

    #[test]
    fn admin_owner_filter_is_unscoped() {
        let admin = AuthContext {
            user_id: Uuid::nil(),
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: Scope::all().into_iter().collect(),
            expires_at: None,
        };
        assert!(admin.is_admin());
        assert_eq!(admin.owner_filter(), None);
        assert!(admin.requires(Scope::Enroll).is_ok());

        let uid = Uuid::new_v4();
        let user = AuthContext {
            user_id: uid,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: std::iter::once(Scope::Read).collect(),
            expires_at: None,
        };
        assert!(!user.is_admin());
        assert_eq!(user.owner_filter(), Some(uid));
        assert!(user.requires(Scope::Read).is_ok());
        assert_eq!(user.requires(Scope::Dispatch), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn sha256_is_stable() {
        assert_eq!(sha256_hex("hello").len(), 64);
        assert_eq!(sha256_hex("hello"), sha256_hex("hello"));
    }

    #[test]
    fn tokens_have_prefix() {
        let s = mint_secret();
        assert_eq!(s.len(), 64);
        assert!(user_token(&s).starts_with("cctui_u_"));
        assert!(machine_token(&s).starts_with("cctui_m_"));
    }

    #[test]
    fn token_preview_keeps_prefix_and_tail() {
        let token = user_token(&mint_secret());
        let preview = token_preview(&token);
        assert!(preview.starts_with("cctui_u_"));
        assert!(preview.contains('…'));
        assert!(token.ends_with(&preview[preview.len() - 4..]));
        assert!(preview.len() < token.len());
        assert!(!token.contains(&preview));
    }

    fn headers(pairs: &[(&str, &str)]) -> http::HeaderMap {
        let mut h = http::HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                http::HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn token_from_cookies_picks_the_auth_pair() {
        let h = headers(&[("cookie", "foo=1; cctui_auth=tok123 ; bar=2")]);
        assert_eq!(token_from_cookies(&h).as_deref(), Some("tok123"));

        assert_eq!(token_from_cookies(&headers(&[("cookie", "foo=1; bar=2")])), None);
        assert_eq!(token_from_cookies(&headers(&[])), None);
    }

    #[test]
    fn bearer_or_cookie_prefers_bearer_then_cookie_and_rejects_other_schemes() {
        assert_eq!(
            bearer_or_cookie(&headers(&[("authorization", "Bearer abc")])).as_deref(),
            Some("abc")
        );
        let h = headers(&[("authorization", "Basic Zm9v"), ("cookie", "cctui_auth=ck")]);
        assert_eq!(bearer_or_cookie(&h).as_deref(), Some("ck"));
        assert_eq!(bearer_or_cookie(&headers(&[("authorization", "Basic Zm9v")])), None);
        assert_eq!(bearer_or_cookie(&headers(&[])), None);
    }

    #[test]
    fn request_is_https_trusts_forwarded_proto_case_insensitively() {
        assert!(request_is_https(&headers(&[("x-forwarded-proto", "https")])));
        assert!(request_is_https(&headers(&[("x-forwarded-proto", "HTTPS")])));
        assert!(!request_is_https(&headers(&[("x-forwarded-proto", "http")])));
        assert!(!request_is_https(&headers(&[])));
    }

    #[test]
    fn auth_cookies_set_hardening_attrs_and_secure_only_over_https() {
        let secure = set_auth_cookie("tok", true);
        assert!(secure.starts_with("cctui_auth=tok;"));
        assert!(secure.contains("HttpOnly"));
        assert!(secure.contains("SameSite=Lax"));
        assert!(secure.contains("Max-Age=31536000"));
        assert!(secure.ends_with("; Secure"));

        let plain = set_auth_cookie("tok", false);
        assert!(!plain.contains("Secure"), "no Secure attr over plain http");

        let cleared = clear_auth_cookie(true);
        assert!(cleared.contains("cctui_auth=;"));
        assert!(cleared.contains("Max-Age=0"));
        assert!(cleared.ends_with("; Secure"));
        assert!(!clear_auth_cookie(false).contains("Secure"));
    }

    #[test]
    fn token_preview_masks_short_tokens_without_leaking_the_secret() {
        let p = token_preview("secret_1234");
        assert!(p.ends_with("1234"));
        assert!(p.contains('•'));
        assert!(!p.contains("secret"));
    }

    #[tokio::test]
    async fn db_failure_is_not_cached_and_env_admin_still_resolves() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let cfg = AuthConfig::new(vec!["admin-secret".into()], pool);

        assert!(cfg.validate("some-user-token").await.is_none());
        assert!(cfg.cache_get(&sha256_hex("some-user-token")).is_none());

        let admin = cfg.validate("admin-secret").await.expect("env admin fallback");
        assert!(admin.is_admin());
        assert!(cfg.cache_get(&sha256_hex("admin-secret")).is_none());
        assert!(cfg.validate("admin-secre").await.is_none());
    }

    /// The env token is a real identity with a revocable `auth_keys` row; the
    /// implicit all-scopes fallback must not resurrect it once revoked.
    #[tokio::test]
    async fn a_revoked_env_admin_token_stops_authenticating() {
        let name = "a_revoked_env_admin_token_stops_authenticating";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let token = format!("env-admin-{}", Uuid::new_v4());
        let cfg = AuthConfig::new(vec![token.clone()], pool.clone());
        cfg.seed_admin().await;
        assert!(
            cfg.validate(&token).await.is_some_and(|c| c.is_admin()),
            "the env token authenticates as admin once seeded"
        );

        let hash = sha256_hex(&token);
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE key_hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();

        let after = AuthConfig::new(vec![token.clone()], pool.clone());
        assert!(
            after.validate(&token).await.is_none(),
            "a revoked env admin token must not resolve"
        );

        sqlx::query("DELETE FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
    }

    /// A restart with a new `CCTUI_ADMIN_TOKENS` never sees the old list, so
    /// nothing revoked the old token's row.
    #[tokio::test]
    async fn an_env_admin_token_dropped_by_a_restart_stops_authenticating() {
        let name = "an_env_admin_token_dropped_by_a_restart_stops_authenticating";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let old = format!("{TOKEN_PREFIX}old-{}", Uuid::new_v4());
        let new = format!("{TOKEN_PREFIX}new-{}", Uuid::new_v4());
        let before = AuthConfig::new(vec![old.clone()], pool.clone());
        before.seed_admin().await;
        assert!(before.validate(&old).await.is_some_and(|c| c.is_admin()));

        for tokens in [vec![new.clone()], Vec::new()] {
            let restarted = AuthConfig::new(tokens.clone(), pool.clone());
            restarted.seed_admin().await;
            assert!(restarted.validate(&old).await.is_none(), "{} configured", tokens.len());
            let why = async |token: &str| {
                let answer = restarted.refusal(token);
                assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
                let body = axum::body::to_bytes(answer.into_body(), 1024).await.unwrap();
                String::from_utf8_lossy(&body).contains(DROPPED_ADMIN_CODE)
            };
            restarted.tell_dropped_admins().await;
            assert!(why(&old).await, "its owner is told why");
            assert!(!why("never-a-token").await, "and nobody else learns anything");
            for token in &tokens {
                assert!(!why(token).await);
            }
            for token in &tokens {
                assert!(restarted.validate(token).await.is_some_and(|c| c.is_admin()));
            }
        }
        let rolled_back = AuthConfig::new(vec![old.clone()], pool.clone());
        assert!(rolled_back.validate(&old).await.is_some_and(|c| c.is_admin()));

        sqlx::query("DELETE FROM auth_keys WHERE key_hash = ANY($1)")
            .bind(vec![sha256_hex(&old), sha256_hex(&new)])
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_unseeded_env_admin_token_seeds_itself_on_first_use() {
        let name = "an_unseeded_env_admin_token_seeds_itself_on_first_use";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");

        let token = format!("env-admin-{}", Uuid::new_v4());
        let cfg = AuthConfig::new(vec![token.clone()], pool.clone());
        assert!(
            cfg.validate(&token).await.is_some_and(|c| c.is_admin()),
            "an env token whose seeding never happened still authenticates"
        );
        let hash = sha256_hex(&token);
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1, "first use seeds the revocable row");

        sqlx::query("DELETE FROM auth_keys WHERE key_hash = $1")
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[test]
    fn admin_tokens_split_on_commas_and_trim() {
        assert_eq!(parse_admin_tokens(" a , b,, ,c"), ["a", "b", "c"]);
        assert!(parse_admin_tokens("").is_empty());
    }

    #[tokio::test]
    async fn an_admin_token_swap_moves_the_break_glass_fallback() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let cfg = AuthConfig::new(vec!["admin-old".into()], pool);
        let clone = cfg.clone();
        assert!(cfg.validate("admin-old").await.is_some_and(|c| c.is_admin()));

        cfg.set_admin_tokens(vec!["admin-new".into()]).await;
        assert!(clone.validate("admin-new").await.is_some_and(|c| c.is_admin()), "clones see it");
        assert!(clone.validate("admin-old").await.is_none());
    }

    #[tokio::test]
    async fn a_rotated_env_admin_token_takes_over_with_no_gap() {
        let name = "a_rotated_env_admin_token_takes_over_with_no_gap";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db");
        let old = format!("env-admin-old-{}", Uuid::new_v4());
        let new = format!("env-admin-new-{}", Uuid::new_v4());
        let cfg = AuthConfig::new(vec![old.clone()], pool.clone());
        cfg.seed_admin().await;
        assert!(cfg.validate(&old).await.is_some_and(|c| c.is_admin()), "cached before the swap");

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = tokio::spawn({
            let (cfg, old, new, stop) = (cfg.clone(), old.clone(), new.clone(), stop.clone());
            async move {
                let mut rounds = 0u32;
                while !stop.load(Ordering::SeqCst) {
                    let either =
                        cfg.validate(&old).await.is_some() || cfg.validate(&new).await.is_some();
                    assert!(either, "neither the old nor the new admin token authenticated");
                    rounds += 1;
                    tokio::task::yield_now().await;
                }
                rounds
            }
        });
        tokio::task::yield_now().await;
        cfg.set_admin_tokens(vec![new.clone()]).await;
        stop.store(true, Ordering::SeqCst);
        assert!(probe.await.expect("the probe never saw a gap") > 0);

        assert!(cfg.validate(&new).await.is_some_and(|c| c.is_admin()), "new token accepted");
        assert!(cfg.validate(&old).await.is_none(), "old token rejected after the swap");
        let fresh = AuthConfig::new(vec![new.clone()], pool.clone());
        assert!(fresh.validate(&old).await.is_none(), "the old row is revoked, not just uncached");

        sqlx::query("DELETE FROM auth_keys WHERE key_hash = ANY($1)")
            .bind(vec![sha256_hex(&old), sha256_hex(&new)])
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn cache_roundtrip() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        let cfg = AuthConfig::new(vec!["admin-secret".into()], pool);
        let ctx = AuthContext {
            user_id: Uuid::nil(),
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: std::iter::once(Scope::Read).collect(),
            expires_at: None,
        };
        cfg.cache_put("h".into(), human(ctx).into(), 0);
        assert!(cfg.cache_get("h").is_some());
        cfg.purge("h");
        assert!(cfg.cache_get("h").is_none());
    }

    fn read_ctx() -> AuthContext {
        AuthContext {
            user_id: Uuid::nil(),
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: std::iter::once(Scope::Read).collect(),
            expires_at: None,
        }
    }

    #[derive(Default)]
    struct RecordingRelay(Mutex<Vec<CachePurge>>);

    impl PurgeRelay for RecordingRelay {
        fn relay(&self, purge: CachePurge) {
            self.0.lock().unwrap().push(purge);
        }
    }

    #[tokio::test]
    async fn purges_are_relayed_to_peers_from_every_clone() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        let cfg = AuthConfig::new(vec![], pool);
        let early_clone = cfg.clone();
        let relay = Arc::new(RecordingRelay::default());
        cfg.set_peers(relay.clone());

        early_clone.purge("h");
        cfg.purge_all();
        assert_eq!(
            *relay.0.lock().unwrap(),
            vec![CachePurge::Key { key_hash: "h".into() }, CachePurge::All]
        );
    }

    #[tokio::test]
    async fn a_relayed_purge_drops_the_entry_without_rebroadcasting() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        let cfg = AuthConfig::new(vec![], pool);
        let relay = Arc::new(RecordingRelay::default());
        cfg.set_peers(relay.clone());
        cfg.cache_put("a".into(), human(read_ctx()).into(), 0);
        cfg.cache_put("b".into(), human(read_ctx()).into(), 0);

        cfg.purge_local(&CachePurge::Key { key_hash: "a".into() });
        assert!(cfg.cache_get("a").is_none());
        assert!(cfg.cache_get("b").is_some());

        cfg.purge_local(&CachePurge::All);
        assert!(cfg.cache_get("b").is_none());
        assert!(relay.0.lock().unwrap().is_empty(), "a peer's purge must not loop back");
    }

    #[tokio::test]
    async fn a_lookup_racing_a_purge_is_not_cached() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        let cfg = AuthConfig::new(vec![], pool);
        let epoch = cfg.epoch.load(Ordering::SeqCst);
        cfg.purge_local(&CachePurge::Key { key_hash: "h".into() });
        cfg.cache_put("h".into(), human(read_ctx()).into(), epoch);
        assert!(cfg.cache_get("h").is_none());
    }

    #[test]
    fn cache_ttl_fallback_is_unchanged() {
        assert_eq!(CACHE_TTL, Duration::from_secs(30));
    }

    #[test]
    fn cache_purge_wire_shape() {
        let key = CachePurge::Key { key_hash: "abc".into() };
        assert_eq!(
            serde_json::to_value(&key).unwrap(),
            serde_json::json!({"op": "key", "key_hash": "abc"})
        );
        assert_eq!(
            serde_json::to_value(CachePurge::All).unwrap(),
            serde_json::json!({"op": "all"})
        );
        assert_eq!(
            serde_json::to_value(CachePurge::ToolGuardSession { session_id: "s".into() }).unwrap(),
            serde_json::json!({"op": "tool_guard_session", "session_id": "s"})
        );
        assert_eq!(
            serde_json::to_value(CachePurge::ToolPolicy { account_id: Uuid::nil() }).unwrap(),
            serde_json::json!({"op": "tool_policy", "account_id": Uuid::nil()})
        );
    }

    fn gated_app(config: AuthConfig) -> axum::Router {
        async fn bound(worker: Option<axum::Extension<BoundSession>>) -> String {
            worker.map(|axum::Extension(BoundSession(id))| id).unwrap_or_default()
        }
        axum::Router::new()
            .route("/api/v1/sessions/dispatch", axum::routing::post(bound))
            .route("/api/v1/sessions/spawn", axum::routing::post(bound))
            .route("/api/v1/sessions/{id}/messages", axum::routing::get(bound))
            .route("/api/v1/sessions", axum::routing::get(bound))
            .route("/api/v1/daemon/sessions/{id}/limits", axum::routing::get(bound))
            .route("/api/v1/daemon/sessions/{id}/blobs/{hash}", axum::routing::get(bound))
            .route("/api/v1/plugins/{id}/backend/{*path}", axum::routing::get(bound))
            .route("/api/v1/ws", axum::routing::get(bound))
            .route("/metrics", axum::routing::get(bound))
            .layer(axum::middleware::from_fn_with_state(config, worker_key_gate))
    }

    async fn gated_status(app: &axum::Router, method: &str, uri: &str, auth: (&str, &str)) -> u16 {
        use tower::ServiceExt;
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(auth.0, auth.1)
            .body(axum::body::Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap().status().as_u16()
    }

    fn full_ctx() -> AuthContext {
        AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id: Some(Uuid::new_v4()),
            scopes: Scope::all().into_iter().collect(),
            expires_at: None,
        }
    }

    fn human(ctx: AuthContext) -> Principal {
        Principal { ctx, bound: None, kind: KeyKind::Human }
    }

    fn worker_principal(bound: &str) -> Principal {
        Principal { ctx: full_ctx(), bound: Some(bound.to_owned()), kind: KeyKind::Worker }
    }

    fn plugin_principal(plugin: &str) -> Principal {
        let mut ctx = full_ctx();
        ctx.machine_id = None;
        ctx.scopes = std::iter::once(Scope::Read).collect();
        Principal { ctx, bound: None, kind: KeyKind::Plugin(plugin.to_owned()) }
    }

    async fn closed_pool() -> PgPool {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        pool
    }

    async fn closed_config() -> AuthConfig {
        AuthConfig::new(Vec::new(), closed_pool().await)
    }

    /// The production layering: the gate outside everything, `auth_middleware`
    /// on the API, login and the dispatcher routes beside it.
    fn layered_app(config: AuthConfig) -> axum::Router {
        axum::Router::new()
            .route("/api/v1/me", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(auth_middleware))
            .layer(axum::Extension(config.clone()))
            .route("/api/v1/auth/login", axum::routing::post(|| async { StatusCode::UNAUTHORIZED }))
            .route(CF_ACCESS_LOGIN_PATH, axum::routing::post(|| async { StatusCode::FORBIDDEN }))
            .route("/api/v1/dispatch/register", axum::routing::post(|| async { "ok" }))
            .route("/api/v1/dispatcher/ws", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(config, worker_key_gate))
    }

    async fn send(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        peer: &str,
    ) -> StatusCode {
        use tower::ServiceExt;
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let mut request = request.body(axum::body::Body::empty()).unwrap();
        let addr = std::net::SocketAddr::new(peer.parse().unwrap(), 4000);
        request.extensions_mut().insert(axum::extract::ConnectInfo(addr));
        app.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn malformed_token_hits_no_database() {
        let config = closed_config().await;
        for token in ["", "garbage", "Bearer cctui_u_x", "CCTUI_U_abc", "cctui-u-abc", "ghp_abc"] {
            assert!(config.validate(token).await.is_none(), "{token:?}");
        }
        let app = layered_app(config.clone());
        assert_eq!(send(&app, "GET", "/api/v1/me", Some("garbage"), "10.0.0.1").await, 401);
        assert_eq!(config.db_lookups(), 0, "no malformed token may reach the database");

        assert!(config.validate("cctui_u_unknown").await.is_none());
        assert_eq!(config.db_lookups(), 1, "a well-formed token is looked up");
    }

    #[tokio::test]
    async fn an_env_admin_token_needs_no_prefix() {
        let config = AuthConfig::new(vec!["break-glass".into()], closed_pool().await);
        assert!(config.validate("break-glass").await.is_some_and(|ctx| ctx.is_admin()));
        assert_eq!(config.db_lookups(), 1);
    }

    #[tokio::test]
    async fn unknown_token_is_negatively_cached() {
        let name = "unknown_token_is_negatively_cached";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let config = AuthConfig::new(Vec::new(), pool);
        let token = user_token(&mint_secret());
        for _ in 0..3 {
            assert!(config.validate(&token).await.is_none());
        }
        assert_eq!(config.db_lookups(), 1, "repeats of a miss are answered from the cache");
        config.purge_all();
        assert!(config.validate(&token).await.is_none());
        assert_eq!(config.db_lookups(), 2, "a purge drops cached misses");
    }

    #[tokio::test]
    async fn key_minted_after_a_cached_miss_works_immediately() {
        let name = "key_minted_after_a_cached_miss_works_immediately";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("miss-then-mint-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        crate::store::acls::set_user_ceiling(&mut conn, uid, &[Scope::Read]).await.unwrap();
        drop(conn);
        let config = AuthConfig::new(Vec::new(), pool.clone());
        let token = user_token(&mint_secret());
        assert!(config.validate(&token).await.is_none());

        let hash = sha256_hex(&token);
        let key = NewKey {
            user_id: uid,
            key_hash: &hash,
            key_preview: None,
            label: Some("minted after a miss"),
            kind: "user",
            machine_id: None,
            dispatcher_id: None,
            session_id: None,
            passkey_id: None,
        };
        register_key(&pool, key, crate::key_authority::Grant::fixture([Scope::Read], None))
            .await
            .unwrap();
        let ctx = config.validate(&token).await.expect("the new key works at once");
        assert_eq!(ctx.user_id, uid);
    }

    #[tokio::test]
    async fn auth_resolves_once_per_request() {
        let config = closed_config().await;
        let mut ctx = full_ctx();
        ctx.machine_id = None;
        config.seed_principal(&sha256_hex("cctui_u_once"), human(ctx));
        let app = layered_app(config.clone());
        assert_eq!(send(&app, "GET", "/api/v1/me", Some("cctui_u_once"), "10.0.0.1").await, 200);
        assert_eq!(config.lookups(), 1, "the gate's answer is reused by auth_middleware");
        assert_eq!(send(&app, "GET", "/api/v1/me", Some("cctui_u_nobody"), "10.0.0.1").await, 401);
        assert_eq!((config.lookups(), config.db_lookups()), (2, 1));
    }

    #[tokio::test]
    async fn repeated_auth_failures_are_throttled_per_caller() {
        let config = closed_config().await;
        config.seed_principal(&sha256_hex("cctui_u_good"), human(full_ctx()));
        let app = layered_app(config.clone());
        let attacker = "203.0.113.9";
        for i in 0..AUTH_FAILURES_PER_MIN {
            let token = format!("cctui_u_bad{i}");
            assert_eq!(send(&app, "GET", "/api/v1/me", Some(&token), attacker).await, 401);
        }
        let spent = config.db_lookups();
        assert_eq!(send(&app, "GET", "/api/v1/me", Some("cctui_u_more"), attacker).await, 429);
        assert_eq!(config.db_lookups(), spent, "a throttled caller costs no lookup");
        assert_eq!(
            send(&app, "GET", "/api/v1/me", Some("cctui_u_good"), attacker).await,
            200,
            "a known key still works from that address"
        );
        let other = "198.51.100.7";
        assert_eq!(send(&app, "GET", "/api/v1/me", Some("cctui_u_x"), other).await, 401);
    }

    #[tokio::test]
    async fn a_dead_cookie_is_not_throttled_by_its_own_page_loads() {
        let name = "a_dead_cookie_is_not_throttled_by_its_own_page_loads";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = PgPool::connect(&url).await.expect("connect test db");
        let config = AuthConfig::new(Vec::new(), pool);
        let app = layered_app(config.clone());
        let token = user_token(&mint_secret());
        for _ in 0..AUTH_FAILURES_PER_MIN + 10 {
            assert_eq!(send(&app, "GET", "/api/v1/me", Some(&token), "10.0.0.1").await, 401);
        }
        assert_eq!(config.db_lookups(), 1);
    }

    #[tokio::test]
    async fn login_failures_are_throttled_per_caller() {
        let app = layered_app(closed_config().await);
        for _ in 0..AUTH_FAILURES_PER_MIN {
            assert_eq!(send(&app, "POST", "/api/v1/auth/login", None, "203.0.113.9").await, 401);
        }
        assert_eq!(send(&app, "POST", "/api/v1/auth/login", None, "203.0.113.9").await, 429);
        assert_eq!(send(&app, "POST", "/api/v1/auth/login", None, "198.51.100.7").await, 401);
    }

    #[tokio::test]
    async fn access_association_failures_are_throttled_per_caller() {
        let app = layered_app(closed_config().await);
        for _ in 0..AUTH_FAILURES_PER_MIN {
            assert_eq!(send(&app, "POST", CF_ACCESS_LOGIN_PATH, None, "203.0.113.9").await, 403);
        }
        assert_eq!(send(&app, "POST", CF_ACCESS_LOGIN_PATH, None, "203.0.113.9").await, 429);
        assert_eq!(send(&app, "POST", CF_ACCESS_LOGIN_PATH, None, "198.51.100.7").await, 403);
    }

    #[tokio::test]
    async fn dispatcher_key_passes_the_gate_to_its_routes() {
        let config = closed_config().await;
        let mut ctx = full_ctx();
        ctx.machine_id = None;
        ctx.scopes = [Scope::Read, Scope::Spawn, Scope::Dispatch].into();
        let dispatcher = Principal { ctx, bound: None, kind: KeyKind::Dispatcher };
        config.seed_principal(&sha256_hex("cctui_m_dispatcher"), dispatcher);
        let app = layered_app(config);
        for (method, uri) in
            [("POST", "/api/v1/dispatch/register"), ("GET", "/api/v1/dispatcher/ws")]
        {
            let status = send(&app, method, uri, Some("cctui_m_dispatcher"), "10.0.0.1").await;
            assert_eq!(status, 200, "{uri}");
        }
    }

    #[test]
    fn plugin_backend_route_names_only_the_proxy_prefix() {
        assert_eq!(
            plugin_backend_route("/api/v1/plugins/ghreview/backend/v1/status"),
            Some("ghreview")
        );
        assert_eq!(
            plugin_backend_route("/api/v1/plugins/ghreview/backend/x/%2F/y"),
            Some("ghreview")
        );
        for path in [
            "/api/v1/plugins/ghreview/backend",
            "/api/v1/plugins/ghreview/backend/",
            "/api/v1/plugins/ghreview/backend//x",
            "/api/v1/plugins/ghreview",
            "/api/v1/plugins",
            "/api/v1/plugins//backend/x",
            "/api/v1/plugins/%67hreview/backend/x",
            "/api/v1/admin/plugins/ghreview/backend/x",
            "/api/v1/sessions",
            "/metrics",
        ] {
            assert_eq!(plugin_backend_route(path), None, "{path}");
        }
    }

    #[test]
    fn a_key_kind_is_classified_from_its_row() {
        let kind_of = |kind, label, machine, dispatcher| {
            KeyKind::classify(kind, label, machine, dispatcher).expect("a kind")
        };
        assert_eq!(kind_of("ephemeral", None, true, false), KeyKind::Worker);
        assert_eq!(kind_of("dispatcher", None, false, false), KeyKind::Dispatcher);
        assert_eq!(kind_of("user", None, false, true), KeyKind::Dispatcher);
        assert_eq!(kind_of("machine", None, false, false), KeyKind::Machine);
        assert_eq!(kind_of("user", None, true, false), KeyKind::Machine);
        assert_eq!(
            kind_of("plugin", Some("plugin:ghreview"), false, false),
            KeyKind::Plugin("ghreview".to_owned())
        );
        assert_eq!(
            kind_of("plugin", Some("renamed"), false, false),
            KeyKind::Plugin(String::new()),
            "a plugin key whose label names no plugin reaches no backend"
        );
        for human in ["user", "admin", "passkey", "session"] {
            assert_eq!(kind_of(human, None, false, false), KeyKind::Human, "{human}");
        }
        for (machine, dispatcher) in [(false, false), (true, false), (false, true)] {
            let label = Some("plugin:ghreview");
            assert_eq!(
                KeyKind::classify("client", label, machine, dispatcher),
                None,
                "a client key is nothing without its binding"
            );
        }
    }

    #[tokio::test]
    async fn a_plugin_token_reaches_only_its_own_backend() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let config = AuthConfig::new(Vec::new(), pool);
        config.seed_principal(&sha256_hex("plugin-key"), plugin_principal("ghreview"));
        config.seed_principal(&sha256_hex("orphan-key"), plugin_principal(""));
        let app = gated_app(config);
        let plugin = ("Authorization", "Bearer plugin-key");

        let own = "/api/v1/plugins/ghreview/backend/v1/status";
        assert_eq!(gated_status(&app, "GET", own, plugin).await, 200);
        let cookie = ("Cookie", "cctui_auth=plugin-key");
        assert_eq!(gated_status(&app, "GET", own, cookie).await, 200);
        for path in [
            "/api/v1/plugins/other/backend/v1/status",
            "/api/v1/sessions",
            "/api/v1/sessions/s-1/messages",
            "/api/v1/daemon/sessions/s-1/limits",
            "/api/v1/ws",
            "/metrics",
        ] {
            assert_eq!(gated_status(&app, "GET", path, plugin).await, 403, "{path}");
            assert_eq!(gated_status(&app, "GET", path, cookie).await, 403, "{path}");
        }
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/spawn", plugin).await, 403);

        let orphan = ("Authorization", "Bearer orphan-key");
        assert_eq!(gated_status(&app, "GET", own, orphan).await, 403);
    }

    #[tokio::test]
    async fn the_middleware_hands_routes_the_key_kind() {
        use tower::ServiceExt;
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let config = AuthConfig::new(Vec::new(), pool);
        config.seed_principal(&sha256_hex("plugin-key"), plugin_principal("ghreview"));
        let app = axum::Router::new()
            .route(
                "/kind",
                axum::routing::get(|axum::Extension(kind): axum::Extension<KeyKind>| async move {
                    format!("{kind:?}")
                }),
            )
            .layer(axum::middleware::from_fn(auth_middleware))
            .layer(axum::Extension(config));
        let request = Request::builder()
            .uri("/kind")
            .header("Authorization", "Bearer plugin-key")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), 64).await.unwrap();
        assert_eq!(body.as_ref(), br#"Plugin("ghreview")"#);
    }

    #[tokio::test]
    async fn plugin_and_dispatcher_keys_resolve_as_non_human() {
        let name = "plugin_and_dispatcher_keys_resolve_as_non_human";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("key-kind-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        crate::store::acls::set_user_ceiling(&mut conn, uid, &Scope::all()).await.unwrap();
        drop(conn);
        let config = AuthConfig::new(Vec::new(), pool.clone());
        let mut kinds = Vec::new();
        for (kind, label) in
            [("plugin", Some("plugin:ghreview")), ("dispatcher", None), ("user", None)]
        {
            let token = format!("cctui_u_{kind}-{uid}");
            let key = NewKey {
                user_id: uid,
                key_hash: &sha256_hex(&token),
                key_preview: None,
                label,
                kind,
                machine_id: None,
                dispatcher_id: None,
                session_id: None,
                passkey_id: None,
            };
            register_key(&pool, key, crate::key_authority::Grant::fixture([Scope::Read], None))
                .await
                .unwrap();
            let principal = config.validate_principal(&token).await.expect("the key resolves");
            let human = is_human_credential(&pool, &principal.ctx).await.unwrap();
            kinds.push((principal.kind, human));
        }
        assert_eq!(
            kinds,
            [
                (KeyKind::Plugin("ghreview".to_owned()), false),
                (KeyKind::Dispatcher, false),
                (KeyKind::Human, true),
            ]
        );
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.unwrap();
    }

    #[test]
    fn worker_route_admits_only_the_worker_paths() {
        use http::Method;
        for path in [
            "/api/v1/daemon/ws",
            "/api/v1/daemon/auth",
            "/api/v1/daemon/version",
            "/api/v1/manifest/daemon",
            "/api/v1/daemon/binary/linux-amd64",
            "/api/v1/daemon/blobs/abc",
            "/api/v1/daemon/update-hook/run-1",
            "/api/v1/dispatch/d-1/env",
        ] {
            assert_eq!(worker_route(&Method::GET, path), WorkerRoute::Open, "{path}");
        }
        assert_eq!(worker_route(&Method::GET, "/api/v1/sessions"), WorkerRoute::Open);
        assert_eq!(
            worker_route(&Method::GET, "/api/v1/daemon/sessions/s-1/gateway-env"),
            WorkerRoute::Session("s-1")
        );
        assert_eq!(
            worker_route(&Method::POST, "/api/v1/daemon/sessions/s-1/user-actions/tick"),
            WorkerRoute::Session("s-1")
        );
        for path in [
            "/api/v1/sessions/dispatch",
            "/api/v1/sessions/spawn",
            "/api/v1/sessions/s-2/messages",
            "/api/v1/ws",
            "/api/v1/me",
            "/api/v1/dispatch/register",
            "/api/v1/daemon/sessions/s-1",
            "/api/v1/daemon/../sessions/spawn",
            "/api/v1/daemon/sessions/%2e%2e/limits",
            "/api/v1/daemon//sessions/s-1/limits",
            "/metrics",
        ] {
            assert_eq!(worker_route(&Method::GET, path), WorkerRoute::Denied, "{path}");
            assert_eq!(worker_route(&Method::POST, path), WorkerRoute::Denied, "{path}");
        }
        assert_eq!(worker_route(&Method::POST, "/api/v1/sessions"), WorkerRoute::Denied);
    }

    #[test]
    fn worker_key_scopes_keep_only_read() {
        let all: BTreeSet<Scope> = Scope::all().into_iter().collect();
        assert_eq!(worker_key_scopes(&all), std::iter::once(Scope::Read).collect::<BTreeSet<_>>());
        let none: BTreeSet<Scope> = std::iter::once(Scope::Dispatch).collect();
        assert!(worker_key_scopes(&none).is_empty());
    }

    #[tokio::test]
    async fn a_worker_key_is_refused_dispatch_spawn_and_foreign_routes() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let config = AuthConfig::new(Vec::new(), pool);
        config.seed_principal(&sha256_hex("worker-key"), worker_principal("s-own"));
        config.seed_principal(&sha256_hex("user-key"), human(full_ctx()));
        let app = gated_app(config);
        let worker = ("Authorization", "Bearer worker-key");

        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/dispatch", worker).await, 403);
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/spawn", worker).await, 403);
        assert_eq!(gated_status(&app, "GET", "/api/v1/sessions/s-own/messages", worker).await, 403);
        let cookie = ("Cookie", "cctui_auth=worker-key");
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/spawn", cookie).await, 403);

        let own = "/api/v1/daemon/sessions/s-own/limits";
        assert_eq!(gated_status(&app, "GET", own, worker).await, 200);
        assert_eq!(gated_status(&app, "GET", "/api/v1/sessions", worker).await, 200);

        let user = ("Authorization", "Bearer user-key");
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/dispatch", user).await, 200);
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/spawn", user).await, 200);
    }

    #[tokio::test]
    async fn the_gate_tells_the_session_list_which_session_is_the_workers() {
        use tower::ServiceExt;
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let config = AuthConfig::new(Vec::new(), pool);
        config.seed_principal(&sha256_hex("worker-key"), worker_principal("s-own"));
        let request = Request::builder()
            .uri("/api/v1/sessions")
            .header("Authorization", "Bearer worker-key")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = gated_app(config).oneshot(request).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), 64).await.unwrap();
        assert_eq!(body.as_ref(), b"s-own");
    }

    #[tokio::test]
    async fn a_minted_worker_key_reaches_only_its_own_session_tree() {
        let name = "a_minted_worker_key_reaches_only_its_own_session_tree";
        let Some(url) = crate::test_support::db_url(name) else { return };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("worker-gate-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        crate::store::acls::set_user_ceiling(&mut conn, uid, &Scope::all()).await.unwrap();
        drop(conn);
        let own = format!("own-{uid}");
        let (child, grandchild) = (format!("child-{uid}"), format!("grandchild-{uid}"));
        let token = format!("cctui_m_worker-{uid}");
        let key_id: Uuid = sqlx::query_scalar(
            "INSERT INTO auth_keys (user_id, key_hash, kind, session_id, expires_at) \
             VALUES ($1, $2, 'ephemeral', $3, now() + interval '1 hour') RETURNING id",
        )
        .bind(uid)
        .bind(sha256_hex(&token))
        .bind(&own)
        .fetch_one(&pool)
        .await
        .unwrap();
        crate::store::acls::grant_key(&pool, key_id, Scope::all()).await.unwrap();
        for (parent, kid) in [(&own, &child), (&child, &grandchild)] {
            sqlx::query(
                "INSERT INTO spawn_tree_grants (root_id, parent_id, child_id, budget_usd) \
                 VALUES ($1, $2, $3, 0)",
            )
            .bind(&own)
            .bind(parent)
            .bind(kid)
            .execute(&pool)
            .await
            .unwrap();
        }

        let config = AuthConfig::new(Vec::new(), pool);
        let (ctx, bound) = config.validate_bound(&token).await.expect("the worker key resolves");
        assert_eq!(bound.as_deref(), Some(own.as_str()));
        assert_eq!(ctx.scopes, std::iter::once(Scope::Read).collect::<BTreeSet<_>>());

        let app = gated_app(config);
        let bearer = format!("Bearer {token}");
        let worker = ("Authorization", bearer.as_str());
        let limits = |id: &str| format!("/api/v1/daemon/sessions/{id}/limits");
        assert_eq!(gated_status(&app, "GET", &limits(&own), worker).await, 200);
        assert_eq!(gated_status(&app, "GET", &limits(&grandchild), worker).await, 200);
        assert_eq!(gated_status(&app, "GET", &limits(&format!("other-{uid}")), worker).await, 403);
        // Workers share machines, so the machine alone must not open a file.
        let file = |id: &str| format!("/api/v1/daemon/sessions/{id}/blobs/{}", "a".repeat(64));
        assert_eq!(gated_status(&app, "GET", &file(&own), worker).await, 200);
        assert_eq!(gated_status(&app, "GET", &file(&format!("other-{uid}")), worker).await, 403);
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/dispatch", worker).await, 403);
        assert_eq!(gated_status(&app, "POST", "/api/v1/sessions/spawn", worker).await, 403);
    }

    #[test]
    fn the_cache_ttl_is_capped_at_the_keys_deadline() {
        let now = Instant::now();
        let soon = now + Duration::from_secs(5);
        assert_eq!(cache_expiry(now, None), now + CACHE_TTL);
        assert_eq!(cache_expiry(now, Some(soon)), soon);
        assert_eq!(cache_expiry(now, Some(now + Duration::from_mins(10))), now + CACHE_TTL);
        assert_eq!(deadline(now, -3.0), now);
        assert_eq!(deadline(now, 2.5), now + Duration::from_millis(2500));
    }

    #[tokio::test]
    async fn a_cache_entry_is_refused_once_its_key_expires_inside_the_ttl() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        let cfg = AuthConfig::new(vec![], pool);
        let deadline = Some(Instant::now() + Duration::from_millis(50));
        cfg.cache_put("h".into(), Lookup { principal: human(read_ctx()), deadline }, 0);
        assert!(cfg.cache_get("h").is_some());
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(cfg.cache_get("h").is_none());
        let deadline = Some(Instant::now());
        cfg.cache_put("past".into(), Lookup { principal: human(read_ctx()), deadline }, 0);
        assert!(cfg.cache_get("past").is_none(), "a key past its deadline is never cached");
    }

    async fn seeded_key(
        pool: &PgPool,
        scopes: &[Scope],
        expires_in: Option<f64>,
    ) -> (Uuid, String) {
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("socket-cred-{uid}"))
            .bind(format!("kh-{uid}"))
            .execute(pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        crate::store::acls::set_user_ceiling(&mut conn, uid, scopes).await.unwrap();
        drop(conn);
        let token = user_token(&mint_secret());
        let key_id: Uuid = sqlx::query_scalar(
            "INSERT INTO auth_keys (user_id, key_hash, kind, expires_at) \
             VALUES ($1, $2, 'user', now() + make_interval(secs => $3)) RETURNING id",
        )
        .bind(uid)
        .bind(sha256_hex(&token))
        .bind(expires_in)
        .fetch_one(pool)
        .await
        .unwrap();
        crate::store::acls::grant_key(pool, key_id, scopes.iter().copied()).await.unwrap();
        (uid, token)
    }

    async fn test_pool(name: &str) -> Option<PgPool> {
        let url = crate::test_support::db_url(name)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    #[tokio::test]
    async fn a_cached_key_expiring_within_the_ttl_is_refused_right_after_expiry() {
        let name = "a_cached_key_expiring_within_the_ttl_is_refused_right_after_expiry";
        let Some(pool) = test_pool(name).await else { return };
        let (_, token) = seeded_key(&pool, &[Scope::Read], Some(1.5)).await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        assert!(cfg.validate(&token).await.is_some(), "the key is live");
        assert!(cfg.is_cached(&sha256_hex(&token)), "the answer is cached");
        tokio::time::sleep(Duration::from_millis(1700)).await;
        assert!(!cfg.is_cached(&sha256_hex(&token)), "the cache entry died with the key");
        let lookups = cfg.db_lookups();
        assert!(cfg.validate(&token).await.is_none(), "the expired key is refused");
        assert_eq!(cfg.db_lookups(), lookups + 1, "the refusal came from the database");
    }

    #[tokio::test]
    async fn a_worker_whose_issuer_expires_during_a_slow_lookup_is_refused_and_not_cached() {
        let name = "a_worker_whose_issuer_expires_during_a_slow_lookup_is_refused_and_not_cached";
        let Some(pool) = test_pool(name).await else { return };
        let (uid, issuer) = seeded_key(&pool, &[Scope::Read], Some(1.0)).await;
        let issuer_id: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
            .bind(sha256_hex(&issuer))
            .fetch_one(&pool)
            .await
            .unwrap();
        let worker = user_token(&mint_secret());
        let worker_id: Uuid = sqlx::query_scalar(
            "INSERT INTO auth_keys (user_id, key_hash, kind, issuer_key_id, expires_at) \
             VALUES ($1, $2, 'user', $3, now() + interval '1 hour') RETURNING id",
        )
        .bind(uid)
        .bind(sha256_hex(&worker))
        .bind(issuer_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        crate::store::acls::grant_key(&pool, worker_id, [Scope::Read]).await.unwrap();

        let cfg = AuthConfig::new(Vec::new(), pool);
        let resolved = SLOW_GRANTS.scope(Duration::from_millis(1500), cfg.validate(&worker)).await;
        assert!(resolved.is_none(), "the issuer expired while the grants were read");
        assert!(!cfg.is_cached(&sha256_hex(&worker)), "an expired worker is never cached");
    }

    /// A worker key living an hour, issued by a requester key living an hour,
    /// bound to a running dispatcher whose key expires in `dispatcher_secs`.
    async fn dispatched_worker(pool: &PgPool, dispatcher_secs: f64) -> String {
        let (uid, requester) = seeded_key(pool, &[Scope::Read], Some(3600.0)).await;
        let requester: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
            .bind(sha256_hex(&requester))
            .fetch_one(pool)
            .await
            .unwrap();
        let dispatcher = Uuid::new_v4();
        let dispatcher_hash = sha256_hex(&mint_secret());
        sqlx::query(
            "INSERT INTO dispatchers (id, user_id, name, kind, key_hash) \
             VALUES ($1, $2, $3, 'kubernetes', $4)",
        )
        .bind(dispatcher)
        .bind(uid)
        .bind(format!("deadline-{dispatcher}"))
        .bind(&dispatcher_hash)
        .execute(pool)
        .await
        .unwrap();
        let soon =
            chrono::Utc::now() + chrono::TimeDelta::milliseconds((dispatcher_secs * 1e3) as i64);
        let key = |key_hash, kind, dispatcher_id, session_id| NewKey {
            user_id: uid,
            key_hash,
            key_preview: None,
            label: None,
            kind,
            machine_id: None,
            dispatcher_id,
            session_id,
            passkey_id: None,
        };
        let grant =
            crate::key_authority::Grant::fixture([Scope::Read, Scope::Dispatch], Some(soon));
        register_key(pool, key(&dispatcher_hash, "dispatcher", Some(dispatcher), None), grant)
            .await
            .unwrap();
        let worker = user_token(&mint_secret());
        let hour = chrono::Utc::now() + chrono::TimeDelta::hours(1);
        let grant = crate::key_authority::Grant::fixture([Scope::Read], Some(hour));
        let worker_hash = sha256_hex(&worker);
        let id = register_key(
            pool,
            key(&worker_hash, "ephemeral", None, Some("deadline-worker")),
            grant,
        )
        .await
        .unwrap();
        crate::key_authority::bind_worker_key(pool, id, dispatcher).await.unwrap();
        crate::key_authority::bind_worker_issuer(pool, id, requester).await.unwrap();
        worker
    }

    #[tokio::test]
    async fn a_worker_is_refused_on_a_fresh_lookup_once_its_dispatchers_key_expires() {
        let name = "a_worker_is_refused_on_a_fresh_lookup_once_its_dispatchers_key_expires";
        let Some(pool) = test_pool(name).await else { return };
        let worker = dispatched_worker(&pool, 1.0).await;
        assert!(AuthConfig::new(Vec::new(), pool.clone()).validate(&worker).await.is_some());
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        assert!(cfg.validate(&worker).await.is_none(), "the dispatcher's key expired");
    }

    #[tokio::test]
    async fn a_cached_worker_is_refused_once_its_dispatchers_key_expires() {
        let name = "a_cached_worker_is_refused_once_its_dispatchers_key_expires";
        let Some(pool) = test_pool(name).await else { return };
        let worker = dispatched_worker(&pool, 1.0).await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        assert!(cfg.validate(&worker).await.is_some(), "the worker resolves");
        assert!(cfg.is_cached(&sha256_hex(&worker)), "and is cached");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!cfg.is_cached(&sha256_hex(&worker)), "the entry died with the dispatcher's key");
        assert!(cfg.validate(&worker).await.is_none(), "the dispatcher's key expired");
    }

    #[tokio::test]
    async fn a_worker_whose_dispatcher_expires_during_a_slow_lookup_is_refused_and_not_cached() {
        let name =
            "a_worker_whose_dispatcher_expires_during_a_slow_lookup_is_refused_and_not_cached";
        let Some(pool) = test_pool(name).await else { return };
        let worker = dispatched_worker(&pool, 1.0).await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        let resolved = SLOW_GRANTS.scope(Duration::from_millis(1500), cfg.validate(&worker)).await;
        assert!(resolved.is_none(), "the dispatcher's key expired while the grants were read");
        assert!(!cfg.is_cached(&sha256_hex(&worker)), "an expired worker is never cached");
    }

    fn socket_sink() -> (
        impl futures_util::Sink<axum::extract::ws::Message, Error = ()> + Unpin,
        tokio::sync::mpsc::UnboundedReceiver<axum::extract::ws::Message>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let sink = Box::pin(futures_util::sink::unfold(tx, |tx, msg| async move {
            tx.send(msg).map_err(|_| ())?;
            Ok::<_, ()>(tx)
        }));
        (sink, rx)
    }

    fn admin_ctx() -> AuthContext {
        AuthContext {
            user_id: Uuid::new_v4(),
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read, Scope::Spawn, Scope::Admin].into(),
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn a_socket_credential_holds_only_while_user_and_scopes_are_unchanged() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        let token = "cctui_u_socket";
        let hash = sha256_hex(token);
        let ctx = admin_ctx();
        cfg.seed_principal(&hash, human(ctx.clone()));
        let credential = SocketCredential::new(cfg.clone(), token.into(), &ctx);
        assert_eq!(credential.standing().await, Standing::Holds, "unchanged");

        let mut demoted = ctx.clone();
        demoted.scopes.remove(&Scope::Admin);
        cfg.seed_principal(&hash, human(demoted));
        assert_eq!(credential.standing().await, Standing::Lapsed, "admin dropped");

        let mut other = ctx.clone();
        other.user_id = Uuid::new_v4();
        cfg.seed_principal(&hash, human(other));
        assert_eq!(credential.standing().await, Standing::Lapsed, "another user");

        cfg.seed_principal(&hash, human(ctx.clone()));
        assert_eq!(credential.standing().await, Standing::Holds, "restored");
        cfg.purge_local(&CachePurge::Key { key_hash: hash.clone() });
        assert_eq!(credential.standing().await, Standing::Unknown, "the database is down");

        cfg.seed_denial(&hash);
        assert_eq!(credential.standing().await, Standing::Lapsed, "refused");
    }

    #[test]
    fn a_standing_tells_a_denial_from_a_lookup_error() {
        assert_eq!(Standing::of(Ok::<_, ()>(Some(1)), &1), Standing::Holds);
        assert_eq!(Standing::of(Ok::<_, ()>(Some(2)), &1), Standing::Lapsed);
        assert_eq!(Standing::of(Ok::<Option<i32>, ()>(None), &1), Standing::Lapsed);
        assert_eq!(Standing::of(Err::<Option<i32>, _>(()), &1), Standing::Unknown);
    }

    #[tokio::test]
    async fn a_lookup_error_is_unknown_to_a_socket_and_still_refused_over_http() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        assert!(cfg.recheck("cctui_u_any").await.is_err());
        assert!(cfg.validate_principal("cctui_u_any").await.is_none());
        assert!(matches!(cfg.recheck("not-ours").await, Ok(None)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lapsed_keepalive_sends_the_close_frame_and_fires_the_lapse() {
        let pool = PgPool::connect_lazy("postgres://invalid").unwrap();
        pool.close().await;
        let cfg = AuthConfig::new(Vec::new(), pool);
        let token = "cctui_u_socket";
        let ctx = admin_ctx();
        cfg.seed_principal(&sha256_hex(token), human(ctx.clone()));
        let credential = SocketCredential::new(cfg.clone(), token.into(), &ctx);
        let (mut keepalive, lapse) = Keepalive::new(Duration::from_millis(50), credential);
        let lapse = tokio::spawn(lapse.wait());
        let (mut sink, mut sent) = socket_sink();

        keepalive.tick().await;
        assert!(!keepalive.close_if_lapsed(&mut sink).await);
        assert!(sent.try_recv().is_err(), "nothing sent while the key holds");

        cfg.purge_local(&CachePurge::Key { key_hash: sha256_hex(token) });
        for _ in 0..3 {
            keepalive.tick().await;
            assert!(!keepalive.close_if_lapsed(&mut sink).await, "a lookup error keeps it");
        }
        assert!(sent.try_recv().is_err(), "nothing sent while the answer is unknown");

        cfg.seed_denial(&sha256_hex(token));
        keepalive.tick().await;
        assert!(keepalive.close_if_lapsed(&mut sink).await);
        let Ok(axum::extract::ws::Message::Close(Some(frame))) = sent.try_recv() else {
            panic!("expected a close frame");
        };
        assert_eq!(frame.code, CREDENTIAL_LAPSED_CODE);
        assert_eq!(frame.reason.as_str(), CREDENTIAL_LAPSED_REASON);
        tokio::time::timeout(Duration::from_secs(1), lapse).await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_keepalive_ended_without_a_lapse_never_fires_it() {
        let (keepalive, lapse) = Keepalive::new(Duration::from_millis(50), AlwaysHolds);
        drop(keepalive);
        assert!(tokio::time::timeout(Duration::from_secs(5), lapse.wait()).await.is_err());
    }

    #[tokio::test]
    async fn a_revoked_or_demoted_key_stops_holding_its_socket_credential() {
        let name = "a_revoked_or_demoted_key_stops_holding_its_socket_credential";
        let Some(pool) = test_pool(name).await else { return };
        let all = [Scope::Read, Scope::Spawn, Scope::Admin];
        let cfg = AuthConfig::new(Vec::new(), pool.clone());

        let (_, revoked) = seeded_key(&pool, &all, None).await;
        let ctx = cfg.validate(&revoked).await.expect("the key resolves");
        let credential = SocketCredential::new(cfg.clone(), revoked.clone(), &ctx);
        assert_eq!(credential.standing().await, Standing::Holds);
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE key_hash = $1")
            .bind(sha256_hex(&revoked))
            .execute(&pool)
            .await
            .unwrap();
        cfg.purge(&sha256_hex(&revoked));
        assert_eq!(
            credential.standing().await,
            Standing::Lapsed,
            "a revoked key closes its socket"
        );

        let (uid, demoted) = seeded_key(&pool, &all, None).await;
        let ctx = cfg.validate(&demoted).await.expect("the key resolves");
        assert!(ctx.is_admin());
        let credential = SocketCredential::new(cfg.clone(), demoted, &ctx);
        let mut conn = pool.acquire().await.unwrap();
        crate::store::acls::set_user_ceiling(&mut conn, uid, &[Scope::Read, Scope::Spawn])
            .await
            .unwrap();
        drop(conn);
        cfg.purge_all();
        assert_eq!(
            credential.standing().await,
            Standing::Lapsed,
            "a demoted admin's socket closes"
        );
    }
}
