//! Declarative route authn/authz framework.
//!
//! Every HTTP route is registered through [`Routes::add`], which demands BOTH
//! an [`Authn`] (how identity is proven) and an [`Authz`] (what the principal
//! may do), so "forgetting authorization on a route" cannot compile.
//!
//! The descriptor list ([`Routes::into_parts`]) IS the route table: the axum
//! `Router` is built only from it, and a coverage test walks it to assert every
//! route carries both axes; each route's policy is enforced by
//! [`enforce_route`] inside the outer `auth_middleware`.
//!
//! Enforcement model and the sharing extension point: `docs/authz.md`.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use sqlx::PgPool;
use uuid::Uuid;

use cctui_proto::api::routes;
use cctui_proto::features::FeatureSet;

use crate::auth::{AuthContext, KeyKind, Scope};
use crate::error::AppError;

/// How identity is proven for a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Authn {
    /// No identity required. Only `/health`.
    None,
    /// `Authorization: Bearer <token>` — the regular `auth_middleware` path,
    /// and the gateway's provider-key bearer. Also resolves from the
    /// `HttpOnly` auth cookie (browser + WS upgrade); there is no
    /// `?token=`-on-URI variant.
    Bearer,
    /// A token carried in the request body (daemon/dispatcher `auth`, triggers);
    /// those endpoints keep their inline self-authentication.
    BodyToken,
}

/// The coarse capability a principal exercises on a resource. Not every
/// variant is used by every route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Action {
    Read,
    Write,
    Admin,
}

/// Where a resource id is sourced from when resolving a per-object policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum IdFrom {
    /// A path parameter of the given name (e.g. `IdFrom::Path("id")`).
    Path(&'static str),
}

impl IdFrom {
    #[must_use]
    pub const fn param(self) -> &'static str {
        match self {
            Self::Path(p) => p,
        }
    }
}

/// The kinds of resource the per-object guard knows about. Each has a
/// [`Resource`] owner-resolution impl.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ResourceKind {
    Session,
    /// A session's result, which its dispatch already has before the worker
    /// registers a session row.
    SessionResult,
    User,
    Machine,
}

/// The escape-hatch signature: receives the principal and the resolved id (if any).
#[allow(dead_code)]
pub type AuthzFn = fn(&AuthContext, Option<&str>) -> Result<(), StatusCode>;

/// What a principal may do on a route.
#[derive(Clone)]
#[allow(dead_code)]
pub enum Authz {
    Public,
    /// Any principal holding `read`. Self-scoped list/filter endpoints keep their SQL filter.
    Authenticated,
    /// [`Authz::Authenticated`] plus a write-class scope ([`WRITE_SCOPES`]): a
    /// self-scoped endpoint that changes the caller's sessions or settings.
    Write,
    /// A human principal: a user or admin token with `Read`, never a machine,
    /// dispatcher, worker or plugin key.
    Human,
    /// [`Authz::Human`], or a program with a client key: speech, which holds
    /// nothing of the user's.
    HumanOrClient,
    /// [`Authz::Human`] plus a write-class scope ([`WRITE_SCOPES`]): a person's
    /// route that changes accounts, profiles, context or other settings.
    HumanWrite,
    /// The policy behind it, for a human principal alone; anybody else reads
    /// the sentence.
    ByPerson(&'static Self, &'static str),
    /// [`Authz::ByPerson`], or a program with a client key, which reaches only the
    /// sessions it started.
    ByPersonOrClient(&'static Self, &'static str),
    /// A capability gate, no object: `ctx.requires(scope)`.
    Scope(Scope),
    /// A per-object gate checked by [`authorize_resource`].
    Resource(ResourceKind, Action, IdFrom),
    Custom(AuthzFn),
}

impl std::fmt::Debug for Authz {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Public => write!(f, "Public"),
            Self::Authenticated => write!(f, "Authenticated"),
            Self::Write => write!(f, "Write"),
            Self::Human => write!(f, "Human"),
            Self::HumanOrClient => write!(f, "HumanOrClient"),
            Self::HumanWrite => write!(f, "HumanWrite"),
            Self::ByPerson(policy, _) => write!(f, "ByPerson({policy:?})"),
            Self::ByPersonOrClient(policy, _) => write!(f, "ByPersonOrClient({policy:?})"),
            Self::Scope(s) => write!(f, "Scope({s:?})"),
            Self::Resource(k, a, i) => write!(f, "Resource({k:?}, {a:?}, {i:?})"),
            Self::Custom(_) => write!(f, "Custom(..)"),
        }
    }
}

/// The scopes that let a principal message, kill, fork or reconfigure a
/// session, or edit settings, accounts and what else a person configures.
///
/// Both already confer making an agent run: `spawn` starts sessions,
/// `dispatch` routes work into them.
pub const WRITE_SCOPES: [Scope; 2] = [Scope::Spawn, Scope::Dispatch];

/// Whether `ctx` may read what it owns. `admin` implies every capability.
#[must_use]
pub fn can_read(ctx: &AuthContext) -> bool {
    ctx.is_admin() || ctx.has(Scope::Read)
}

/// Whether `ctx` holds a [`WRITE_SCOPES`] member. `admin` implies every capability.
#[must_use]
pub fn can_write(ctx: &AuthContext) -> bool {
    ctx.is_admin() || WRITE_SCOPES.iter().any(|s| ctx.has(*s))
}

impl Authz {
    /// The scope half of this policy, before any ownership lookup.
    #[must_use]
    pub fn permits_scopes(&self, ctx: &AuthContext, kind: &KeyKind) -> bool {
        match self {
            Self::Public | Self::Custom(_) => true,
            Self::Authenticated => can_read(ctx),
            Self::Write => can_read(ctx) && can_write(ctx),
            Self::Human => crate::auth::human_reader(ctx, kind),
            Self::HumanOrClient => {
                crate::auth::human_reader(ctx, kind) || crate::auth::client_reader(ctx, kind)
            }
            Self::HumanWrite => crate::auth::human_reader(ctx, kind) && can_write(ctx),
            Self::ByPerson(policy, _) => {
                crate::auth::human_reader(ctx, kind) && policy.permits_scopes(ctx, kind)
            }
            Self::ByPersonOrClient(policy, _) => {
                Self::HumanOrClient.permits_scopes(ctx, kind) && policy.permits_scopes(ctx, kind)
            }
            Self::Scope(s) => ctx.has(*s),
            Self::Resource(resource, action, _) => {
                can_read(ctx) && role_permits(ctx, *resource, *action)
            }
        }
    }

    /// What a caller refused by [`Self::permits_scopes`] lacks.
    fn refusal(&self, ctx: &AuthContext, kind: &KeyKind) -> String {
        let person = kind.is_human() && ctx.machine_id.is_none();
        let client = matches!(self, Self::HumanOrClient | Self::ByPersonOrClient(..))
            && kind.client().is_some();
        if let Self::ByPerson(_, why) | Self::ByPersonOrClient(_, why) = self
            && !person
            && !client
        {
            return (*why).to_owned();
        }
        if self.human_only() && !person && !client {
            return "a person's key is needed: machine, dispatcher, worker and plugin keys are \
                    refused here"
                .to_owned();
        }
        let reads = if self.human_only() { ctx.has(Scope::Read) } else { can_read(ctx) };
        let missing = match self {
            Self::Scope(s) => *s,
            _ if reads => self.doc_scope(),
            _ => Scope::Read,
        };
        if missing == Scope::Spawn && !matches!(self, Self::Scope(_)) {
            return "this key needs the `spawn` or `dispatch` scope".to_owned();
        }
        format!("this key needs the `{missing}` scope")
    }

    /// The object half only: the caller has checked [`Self::permits_scopes`].
    /// The id is pre-resolved so this future borrows nothing from the request body.
    async fn enforce(
        &self,
        ctx: &AuthContext,
        id: Option<String>,
        pool: Option<&PgPool>,
    ) -> Result<(), StatusCode> {
        let policy = self.object_policy();
        match policy {
            Self::Public
            | Self::Authenticated
            | Self::Write
            | Self::Human
            | Self::HumanOrClient
            | Self::HumanWrite
            | Self::ByPerson(..)
            | Self::ByPersonOrClient(..)
            | Self::Scope(_) => Ok(()),
            Self::Resource(kind, action, _id_from) => {
                // The caller supplies the pool for every `Resource` policy; its
                // absence is a wiring bug, not a client error.
                let pool = pool.ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
                authorize_resource(*kind, ctx, *action, id.as_deref(), pool).await
            }
            Self::Custom(f) => f(ctx, id.as_deref()),
        }
    }

    /// What the policy says of the object, whoever has to ask.
    #[must_use]
    pub const fn object_policy(&self) -> &Self {
        match self {
            Self::ByPerson(policy, _) | Self::ByPersonOrClient(policy, _) => policy,
            _ => self,
        }
    }

    const fn id_from(&self) -> Option<IdFrom> {
        match self {
            Self::Resource(_, _, id_from) => Some(*id_from),
            Self::ByPerson(policy, _) | Self::ByPersonOrClient(policy, _) => policy.id_from(),
            _ => None,
        }
    }

    #[must_use]
    pub const fn human_only(&self) -> bool {
        matches!(
            self,
            Self::Human
                | Self::HumanOrClient
                | Self::HumanWrite
                | Self::ByPerson(..)
                | Self::ByPersonOrClient(..)
        )
    }

    /// The minimum [`Scope`] advertised in `OpenAPI`/`llms.txt`: `s` for
    /// `Scope(s)`, `spawn` (or `dispatch`) for a write, otherwise `read`.
    /// Per-object routes additionally require ownership.
    #[must_use]
    pub const fn doc_scope(&self) -> Scope {
        match self {
            Self::Scope(s) => *s,
            Self::ByPerson(policy, _) | Self::ByPersonOrClient(policy, _) => policy.doc_scope(),
            Self::Write
            | Self::HumanWrite
            | Self::Resource(_, Action::Write | Action::Admin, _) => Scope::Spawn,
            _ => Scope::Read,
        }
    }
}

// `RawPathParams` is an extractor, not a request extension: it must be run via
// `extract_parts`, never `extensions().get()` (that always returns None).
async fn resolve_id(req: &mut Request, id_from: IdFrom) -> Option<String> {
    use axum::RequestExt;
    let name = id_from.param();
    let raw = req.extract_parts::<axum::extract::RawPathParams>().await.ok()?;
    raw.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string())
}

/// RBAC capability gate, the first step of every per-object decision, route
/// guard and in-handler gate alike. Returning `false` denies with `403`.
///
/// Writes need a [`WRITE_SCOPES`] member. Reads pass here: `read` is required by
/// the route policy, and every in-handler read gate sits behind such a route or
/// a socket that checks it.
fn role_permits(ctx: &AuthContext, _kind: ResourceKind, action: Action) -> bool {
    match action {
        Action::Read => true,
        Action::Write | Action::Admin => can_write(ctx),
    }
}

/// The outcome of a per-object authorization decision; the guard maps it to
/// the HTTP status so the `404`-vs-`403` existence-leak policy lives in one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Allowed,
    /// The object exists but the principal is neither owner nor grantee → `403`.
    Denied,
    /// The object does not exist / has no resolvable owner → `404` (so an id's
    /// existence never leaks across users).
    NotFound,
}

/// One resource type's per-object authorization.
///
/// [`owner_of`](Resource::owner_of) returns `Ok(Some(uid))` for an owned
/// resource, `Ok(None)` when it does not exist, `Err(_)` on a DB error (`500`).
/// [`authorize`](Resource::authorize) composes ownership and share grants for
/// every [`Authz::Resource`] route.
trait Resource {
    /// The `resource_shares.resource_type` for a shareable kind, or `None` when
    /// the kind is ownership-only.
    const SHARE_TYPE: Option<&'static str> = None;

    async fn owner_of(id: &str, pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error>;

    /// Admin bypass, else owner match, else — for a shareable kind — a live
    /// `use` grant, else denied. A grant confers `Read` only: only the owner
    /// edits or administers a shared resource.
    async fn authorize(
        ctx: &AuthContext,
        action: Action,
        id: &str,
        pool: &PgPool,
    ) -> Result<Decision, sqlx::Error> {
        if ctx.is_admin() {
            return Ok(Decision::Allowed);
        }
        match Self::owner_of(id, pool).await? {
            Some(uid) if uid == ctx.user_id => Ok(Decision::Allowed),
            Some(_) => {
                if let (Action::Read, Some(share_type), Ok(uuid)) =
                    (action, Self::SHARE_TYPE, Uuid::parse_str(id))
                    && crate::store::shares::granted(pool, share_type, uuid, ctx.user_id).await?
                {
                    return Ok(Decision::Allowed);
                }
                Ok(Decision::Denied)
            }
            None => Ok(Decision::NotFound),
        }
    }
}

/// Sessions are owned via `sessions.machine_uuid -> machines.user_id`. A row
/// whose own `user_id` disagrees with that machine's owner has no owner.
struct SessionResource;
impl Resource for SessionResource {
    async fn owner_of(id: &str, pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
        let owner: Option<Option<Uuid>> = sqlx::query_scalar(
            "SELECT CASE WHEN s.user_id IS NULL OR s.user_id = m.user_id THEN m.user_id END \
             FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
             WHERE s.id = $1",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        Ok(owner.flatten())
    }
}

/// A session's result: the session rules while the row exists, else the user
/// whose dispatch the id names. Anybody else keeps the `404` of an unknown id.
struct SessionResultResource;
impl Resource for SessionResultResource {
    async fn owner_of(id: &str, pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
        SessionResource::owner_of(id, pool).await
    }

    async fn authorize(
        ctx: &AuthContext,
        action: Action,
        id: &str,
        pool: &PgPool,
    ) -> Result<Decision, sqlx::Error> {
        let decision = SessionResource::authorize(ctx, action, id, pool).await?;
        if decision != Decision::NotFound || action != Action::Read {
            return Ok(decision);
        }
        let dispatched: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatch_records r \
                            WHERE r.session_id = $1 AND r.user_id = $2 \
                              AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id = r.session_id))",
        )
        .bind(id)
        .bind(ctx.user_id)
        .fetch_one(pool)
        .await?;
        Ok(if dispatched { Decision::Allowed } else { Decision::NotFound })
    }
}

pub use crate::resource_owners::{Shareable, shareable_owner};

/// Machines are owned directly (`machines.user_id`). Used by the machine-scoped
/// filesystem route (`fs::list_dirs`). The id is the machine UUID as text.
struct MachineResource;
impl Resource for MachineResource {
    const SHARE_TYPE: Option<&'static str> = Some(Shareable::Machine.as_share_type());
    async fn owner_of(id: &str, pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
        // A non-UUID id can never name a real row → absent (404).
        let Ok(uuid) = Uuid::parse_str(id) else { return Ok(None) };
        shareable_owner(Shareable::Machine, uuid, pool).await
    }
}

/// A user resource's owner is the user itself: the path id IS the owner uid.
struct UserResource;
impl Resource for UserResource {
    async fn owner_of(id: &str, _pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
        Ok(Uuid::parse_str(id).ok())
    }
}

/// The per-object authorization chokepoint for an [`Authz::Resource`] policy:
/// admin → ok; owner → ok; another owner → `403`; unknown owner → `404`.
#[tracing::instrument(target = "otel", skip_all, fields(code.function.name = "authorize_resource", kind = ?kind, user_id = %ctx.user_id, resource_id = ?id))]
async fn authorize_resource(
    kind: ResourceKind,
    ctx: &AuthContext,
    action: Action,
    id: Option<&str>,
    pool: &PgPool,
) -> Result<(), StatusCode> {
    if !role_permits(ctx, kind, action) {
        return Err(StatusCode::FORBIDDEN);
    }
    if ctx.is_admin() {
        return Ok(());
    }
    let Some(id) = id else {
        // A per-object policy with no resolvable id fails closed.
        return Err(StatusCode::FORBIDDEN);
    };
    let decision = match kind {
        ResourceKind::Session => SessionResource::authorize(ctx, action, id, pool).await,
        ResourceKind::SessionResult => {
            SessionResultResource::authorize(ctx, action, id, pool).await
        }
        ResourceKind::Machine => MachineResource::authorize(ctx, action, id, pool).await,
        ResourceKind::User => UserResource::authorize(ctx, action, id, pool).await,
    }
    .map_err(|e| {
        tracing::error!("db error (authz {kind:?}): {e}");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    match decision {
        Decision::Allowed => Ok(()),
        Decision::Denied => Err(StatusCode::FORBIDDEN),
        Decision::NotFound => Err(StatusCode::NOT_FOUND),
    }
}

/// In-handler session-read gate for routes whose declarative guard names a
/// different resource (`fs/file` is machine-scoped in the path but
/// session-scoped in what it serves).
pub async fn authorize_session_read(
    ctx: &AuthContext,
    id: &str,
    pool: &PgPool,
) -> Result<(), StatusCode> {
    authorize_resource(ResourceKind::Session, ctx, Action::Read, Some(id), pool).await
}

/// In-handler session-write gate for routes that name the session in the body.
pub async fn authorize_session_write(
    ctx: &AuthContext,
    id: &str,
    pool: &PgPool,
) -> Result<(), StatusCode> {
    authorize_resource(ResourceKind::Session, ctx, Action::Write, Some(id), pool).await
}

/// In-handler machine-read gate, the same decision the `Resource(Machine, Read)`
/// guard makes, for routes that only learn the machine after a lookup.
pub async fn authorize_machine_read(
    ctx: &AuthContext,
    machine: Uuid,
    pool: &PgPool,
) -> Result<(), StatusCode> {
    let id = machine.to_string();
    authorize_resource(ResourceKind::Machine, ctx, Action::Read, Some(&id), pool).await
}

/// The session owner lookup shared by the HTTP guard and the WS path.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %id))]
pub async fn session_owner(id: &str, pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
    SessionResource::owner_of(id, pool).await
}

/// A registered route. At runtime enforcement keys off the per-route `Authz`
/// extension; these records are the route table read by tests and docs.
#[derive(Debug, Clone)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct RouteDescriptor {
    pub method: Method,
    pub path: &'static str,
    pub authn: Authn,
    pub authz: Authz,
    /// From the proto route table; emitted into the `OpenAPI` `summary` and `llms.txt`.
    pub summary: &'static str,
    /// Registered by [`Routes::add_step_up`], for a method it guards.
    pub step_up: bool,
}

/// Public base prefix every descriptor path nests under.
pub const API_PREFIX: &str = "/api/v1";

/// `/api/v1` paths that answer without a credential.
///
/// Declared here so the descriptor table stays the whole API surface, but
/// mounted outside `auth_middleware`, which 401s a tokenless request before any
/// route layer runs.
pub const PUBLIC_PATHS: &[&str] = &["/hooks/{id}", "/version"];

/// The proto route table's entry for a registered route.
fn tabled(method: &Method, path: &str) -> Option<&'static routes::Route> {
    routes::find(routes::Method::parse(method.as_str())?, path)
}

pub struct Routes<S> {
    router: Router<S>,
    public_router: Router<S>,
    descriptors: Vec<RouteDescriptor>,
    features: FeatureSet,
}

impl<S: Clone + Send + Sync + 'static> Routes<S> {
    #[must_use]
    pub fn new() -> Self {
        Self::with_features(FeatureSet::all())
    }

    /// [`Routes::add`] skips a path whose feature in the proto route table is
    /// not in `features`: it is neither mounted nor described.
    #[must_use]
    pub fn with_features(features: FeatureSet) -> Self {
        Self {
            router: Router::new(),
            public_router: Router::new(),
            descriptors: Vec::new(),
            features,
        }
    }

    fn mounted(&self, methods: &[Method], path: &str) -> bool {
        methods.iter().all(|method| {
            tabled(method, path).is_none_or(|route| self.features.allows(route.feature))
        })
    }

    /// Register one route for every method in `methods`, attaching the
    /// [`Authz`] policy as a per-route layer. A [`PUBLIC_PATHS`] route carries no
    /// policy layer: it has no principal to evaluate.
    #[must_use]
    #[allow(clippy::similar_names, clippy::needless_pass_by_value)]
    pub fn add(
        mut self,
        methods: &[Method],
        path: &'static str,
        handler: MethodRouter<S>,
        authn: Authn,
        authz: Authz,
    ) -> Self {
        let public = authn == Authn::None && matches!(authz, Authz::Public);
        assert_eq!(
            public,
            PUBLIC_PATHS.contains(&path),
            "{path}: a public route is exactly `Authn::None` + `Authz::Public` listed in \
             PUBLIC_PATHS; anything else must authenticate"
        );
        if !self.mounted(methods, path) {
            return self;
        }
        if public {
            // Full path: this router is merged into the outer app, not nested.
            self.public_router = self.public_router.route(&format!("{API_PREFIX}{path}"), handler);
        } else {
            let policy = Arc::new(authz.clone());
            // `route_layer` runs inside the outer `auth_middleware` and only for this
            // route; a global `.layer` would run before the matched route is known.
            let handler =
                handler.route_layer(middleware::from_fn_with_state(policy, enforce_route));
            self.router = self.router.route(path, handler);
        }
        for method in methods {
            self.descriptors.push(RouteDescriptor {
                method: method.clone(),
                path,
                authn,
                authz: authz.clone(),
                summary: tabled(method, path).map_or("", |route| route.summary),
                step_up: false,
            });
        }
        self
    }

    /// [`Routes::add`] for a route whose POST hands out a credential that
    /// outlives a browser session, whose PATCH widens one, or whose DELETE
    /// takes a passkey away: see [`crate::step_up`]. The policy runs first, so nobody is asked for a
    /// passkey to be refused afterwards.
    #[must_use]
    #[allow(clippy::similar_names)]
    pub fn add_step_up(
        self,
        methods: &[Method],
        path: &'static str,
        handler: MethodRouter<S>,
        authn: Authn,
        authz: Authz,
    ) -> Self {
        let handler =
            handler.route_layer(middleware::from_fn(crate::step_up::require_recent_sign_in));
        let mut routes = self.add(methods, path, handler, authn, authz);
        let added = |d: &&mut RouteDescriptor| d.path == path && methods.contains(&d.method);
        for route in routes.descriptors.iter_mut().filter(added) {
            route.step_up = crate::step_up::guards(&route.method);
        }
        routes
    }

    pub fn into_parts(self) -> (Router<S>, Router<S>, Vec<RouteDescriptor>) {
        (self.router, self.public_router, self.descriptors)
    }
}

impl<S: Clone + Send + Sync + 'static> Default for Routes<S> {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-route authorization enforcement, attached by [`Routes::add`] via
/// `route_layer`, after `auth_middleware` has populated [`AuthContext`].
async fn enforce_route(
    State(policy): State<Arc<Authz>>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let ctx = request.extensions().get::<AuthContext>().cloned().ok_or(StatusCode::UNAUTHORIZED)?;
    let kind =
        request.extensions().get::<KeyKind>().cloned().unwrap_or_else(|| KeyKind::inferred(&ctx));

    if !policy.permits_scopes(&ctx, &kind) {
        return Ok(AppError::forbidden(policy.refusal(&ctx, &kind)).into_response());
    }

    let id = match policy.id_from() {
        Some(id_from) => resolve_id(&mut request, id_from).await,
        None => None,
    };

    let pool = match policy.object_policy() {
        Authz::Resource(..) => Some(
            request
                .extensions()
                .get::<crate::auth::AuthConfig>()
                .map(|c| c.pool.clone())
                .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
        ),
        _ => None,
    };

    policy.enforce(&ctx, id, pool.as_ref()).await?;
    Ok(next.run(request).await)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::{
        Arc, AuthContext, Authz, KeyKind, Next, Request, Router, Scope, StatusCode, Uuid,
        enforce_route, middleware,
    };

    #[must_use]
    pub fn admin() -> AuthContext {
        AuthContext {
            user_id: Uuid::nil(),
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: Scope::all().into_iter().collect(),
            expires_at: None,
        }
    }

    #[must_use]
    pub fn user(uid: Uuid) -> AuthContext {
        AuthContext {
            user_id: uid,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: std::iter::once(Scope::Read).collect(),
            expires_at: None,
        }
    }

    /// A one-route router wired exactly as [`Routes::add`] does, optionally under
    /// a layer that mimics `auth_middleware` by inserting an [`AuthContext`].
    pub fn one_route_app(policy: Authz, ctx: Option<AuthContext>) -> Router {
        use axum::routing::get;
        let route = get(|| async { "ok" })
            .route_layer(middleware::from_fn_with_state(Arc::new(policy), enforce_route));
        let app = Router::new().route("/r", route);
        match ctx {
            Some(ctx) => app.layer(middleware::from_fn(move |mut req: Request, next: Next| {
                let ctx = ctx.clone();
                async move {
                    req.extensions_mut().insert(ctx);
                    next.run(req).await
                }
            })),
            None => app,
        }
    }

    /// A one-route router at `path`, so `{id}` resolves, carrying the key kind
    /// and the [`crate::auth::AuthConfig`] a `Resource` policy reads its pool from.
    pub fn route_app(
        path: &str,
        policy: Authz,
        ctx: AuthContext,
        kind: KeyKind,
        cfg: crate::auth::AuthConfig,
    ) -> Router {
        let ok = || async { "ok" };
        let route = axum::routing::get(ok)
            .post(ok)
            .put(ok)
            .patch(ok)
            .delete(ok)
            .route_layer(middleware::from_fn_with_state(Arc::new(policy), enforce_route));
        Router::new().route(path, route).layer(middleware::from_fn(
            move |mut req: Request, next: Next| {
                let (ctx, kind, cfg) = (ctx.clone(), kind.clone(), cfg.clone());
                async move {
                    req.extensions_mut().insert(ctx);
                    req.extensions_mut().insert(kind);
                    req.extensions_mut().insert(cfg);
                    next.run(req).await
                }
            },
        ))
    }

    pub async fn call(app: Router, method: &str, uri: &str) -> StatusCode {
        use axum::body::Body;
        use tower::ServiceExt;
        let request = Request::builder().method(method).uri(uri).body(Body::empty()).unwrap();
        app.oneshot(request).await.unwrap().status()
    }

    pub async fn status_of(app: Router, uri: &str) -> StatusCode {
        use axum::body::Body;
        use tower::ServiceExt;
        app.oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{admin, one_route_app, status_of, user};
    use super::*;

    #[tokio::test]
    async fn human_gate_rejects_machine_keys() {
        let mut machine = user(Uuid::new_v4());
        machine.machine_id = Some(Uuid::new_v4());
        let denied = one_route_app(Authz::Human, Some(machine));
        assert_eq!(status_of(denied, "/r").await, StatusCode::FORBIDDEN);

        let allowed = one_route_app(Authz::Human, Some(user(Uuid::new_v4())));
        assert_eq!(status_of(allowed, "/r").await, StatusCode::OK);
        let admin = one_route_app(Authz::Human, Some(admin()));
        assert_eq!(status_of(admin, "/r").await, StatusCode::OK);
    }

    #[tokio::test]
    async fn human_gate_rejects_dispatcher_worker_and_plugin_keys() {
        use axum::body::Body;
        use tower::ServiceExt;
        let app = |kind: KeyKind| {
            let route = axum::routing::get(|| async { "ok" })
                .route_layer(middleware::from_fn_with_state(Arc::new(Authz::Human), enforce_route));
            Router::new().route("/r", route).layer(middleware::from_fn(
                move |mut req: Request, next: Next| {
                    let kind = kind.clone();
                    async move {
                        req.extensions_mut().insert(user(Uuid::new_v4()));
                        req.extensions_mut().insert(kind);
                        next.run(req).await
                    }
                },
            ))
        };
        let status = |kind: KeyKind| async move {
            app(kind)
                .oneshot(Request::builder().uri("/r").body(Body::empty()).unwrap())
                .await
                .unwrap()
                .status()
        };
        for kind in [
            KeyKind::Dispatcher,
            KeyKind::Worker,
            KeyKind::Machine,
            KeyKind::Plugin("ghreview".to_owned()),
        ] {
            assert_eq!(status(kind.clone()).await, StatusCode::FORBIDDEN, "{kind:?}");
        }
        assert_eq!(status(KeyKind::Human).await, StatusCode::OK);
    }

    /// Admins short-circuit for every kind without touching the (invalid) pool.
    #[tokio::test]
    async fn resource_guard_admin_bypasses_every_kind() {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        let admin = admin();
        for kind in [ResourceKind::Session, ResourceKind::Machine, ResourceKind::User] {
            assert!(
                authorize_resource(kind, &admin, Action::Write, Some("any-id"), &pool)
                    .await
                    .is_ok(),
                "admin should bypass {kind:?}"
            );
        }
    }

    #[tokio::test]
    async fn resource_guard_missing_id_fails_closed() {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        assert_eq!(
            authorize_resource(
                ResourceKind::Session,
                &user(Uuid::new_v4()),
                Action::Read,
                None,
                &pool
            )
            .await,
            Err(StatusCode::FORBIDDEN)
        );
    }

    /// A non-UUID id resolves to unknown (404) without touching the pool.
    #[tokio::test]
    async fn resource_guard_unknown_id_is_404() {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        let u = user(Uuid::new_v4());
        for kind in [ResourceKind::Machine, ResourceKind::User] {
            assert_eq!(
                authorize_resource(kind, &u, Action::Read, Some("not-a-uuid"), &pool).await,
                Err(StatusCode::NOT_FOUND),
                "non-UUID id for {kind:?} should be 404"
            );
        }
    }

    /// `User` needs no DB (the id is the owner): owner 200, other user 403,
    /// unparseable id 404.
    #[tokio::test]
    async fn resource_guard_user_kind_full_matrix() {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        let uid = Uuid::new_v4();
        let mut me = user(uid);
        me.scopes.insert(Scope::Spawn);
        assert!(
            authorize_resource(
                ResourceKind::User,
                &me,
                Action::Write,
                Some(&uid.to_string()),
                &pool
            )
            .await
            .is_ok()
        );
        let other = Uuid::new_v4().to_string();
        assert_eq!(
            authorize_resource(ResourceKind::User, &me, Action::Read, Some(&other), &pool).await,
            Err(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            authorize_resource(ResourceKind::User, &me, Action::Read, Some("nope"), &pool).await,
            Err(StatusCode::NOT_FOUND)
        );
    }

    /// A role rule denying a capability yields `403` before any object lookup.
    #[tokio::test]
    async fn role_seam_denies_with_403_before_object_lookup() {
        fn test_role_permits(_ctx: &AuthContext, kind: ResourceKind, action: Action) -> bool {
            !(kind == ResourceKind::Machine && action == Action::Write)
        }

        let mut writer = user(Uuid::new_v4());
        assert!(!role_permits(&writer, ResourceKind::Machine, Action::Write));
        writer.scopes.insert(Scope::Spawn);
        assert!(role_permits(&writer, ResourceKind::Machine, Action::Write));

        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        let me = user(Uuid::new_v4());

        let gate = |kind, action| -> Result<(), StatusCode> {
            if test_role_permits(&me, kind, action) { Ok(()) } else { Err(StatusCode::FORBIDDEN) }
        };
        assert_eq!(gate(ResourceKind::Machine, Action::Write), Err(StatusCode::FORBIDDEN));
        // Permitted capabilities pass step 1; the object rule would hit the pool.
        assert!(gate(ResourceKind::Machine, Action::Read).is_ok());
        let _ = &pool;
    }

    /// Overriding only [`Resource::authorize`] composes a grant with ownership
    /// without touching the guard.
    #[tokio::test]
    async fn sharing_seam_grant_composes_with_ownership() {
        const OWNER: Uuid = Uuid::from_u128(0x0001);
        const GRANTEE: Uuid = Uuid::from_u128(0x0002);
        const SHARED_ID: &str = "shared-object";

        struct SharedThing;
        impl Resource for SharedThing {
            async fn owner_of(_id: &str, _pool: &PgPool) -> Result<Option<Uuid>, sqlx::Error> {
                Ok(Some(OWNER))
            }
            async fn authorize(
                ctx: &AuthContext,
                _action: Action,
                id: &str,
                pool: &PgPool,
            ) -> Result<Decision, sqlx::Error> {
                if ctx.is_admin() {
                    return Ok(Decision::Allowed);
                }
                if Self::owner_of(id, pool).await? == Some(ctx.user_id) {
                    return Ok(Decision::Allowed);
                }
                if id == SHARED_ID && ctx.user_id == GRANTEE {
                    return Ok(Decision::Allowed);
                }
                Ok(Decision::Denied)
            }
        }

        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();

        assert_eq!(
            SharedThing::authorize(&user(OWNER), Action::Read, "any", &pool).await.unwrap(),
            Decision::Allowed
        );
        assert_eq!(
            SharedThing::authorize(&user(GRANTEE), Action::Read, SHARED_ID, &pool).await.unwrap(),
            Decision::Allowed
        );
        assert_eq!(
            SharedThing::authorize(&user(GRANTEE), Action::Read, "other", &pool).await.unwrap(),
            Decision::Denied
        );
        assert_eq!(
            SharedThing::authorize(&user(Uuid::new_v4()), Action::Read, SHARED_ID, &pool)
                .await
                .unwrap(),
            Decision::Denied
        );
        assert_eq!(
            SharedThing::authorize(&admin(), Action::Write, "whatever", &pool).await.unwrap(),
            Decision::Allowed
        );
    }

    /// Shareable kinds declare a `SHARE_TYPE` the shares table recognizes;
    /// ownership-only kinds declare `None`.
    #[tokio::test]
    async fn session_owner_denies_user_machine_mismatch() {
        let Some(url) = crate::test_support::db_url("session_owner_mismatch") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let (owner, other, machine) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for uid in [owner, other] {
            sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
                .bind(uid)
                .bind(format!("so-{uid}"))
                .bind(format!("kh-{uid}"))
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(machine)
            .bind(owner)
            .bind(machine.to_string())
            .bind(format!("kh-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for user in [Some(owner), Some(other), None] {
            let sid = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO sessions (id, machine_id, working_dir, user_id, machine_uuid) \
                 VALUES ($1, 'm', '/w', $2, $3)",
            )
            .bind(&sid)
            .bind(user)
            .bind(machine)
            .execute(&pool)
            .await
            .unwrap();
            ids.push(sid);
        }
        assert_eq!(session_owner(&ids[0], &pool).await.unwrap(), Some(owner));
        assert_eq!(session_owner(&ids[1], &pool).await.unwrap(), None);
        assert_eq!(session_owner(&ids[2], &pool).await.unwrap(), Some(owner));
    }

    /// A live grant lets the grantee read the shared machine and nothing more:
    /// editing and administering it stay with the owner.
    #[tokio::test]
    async fn a_grant_confers_read_only() {
        let Some(url) = crate::test_support::db_url("grant_confers_read_only") else {
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let (owner, grantee) = (Uuid::new_v4(), Uuid::new_v4());
        for uid in [owner, grantee] {
            sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
                .bind(uid)
                .bind(format!("gr-{uid}"))
                .bind(format!("kh-{uid}"))
                .execute(&pool)
                .await
                .unwrap();
        }
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(machine)
            .bind(owner)
            .bind(format!("gr-machine-{owner}"))
            .bind(format!("kh-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO resource_shares (resource_type, resource_id, grantee_id) \
             VALUES ('machine', $1, $2)",
        )
        .bind(machine)
        .bind(grantee)
        .execute(&pool)
        .await
        .unwrap();

        let id = machine.to_string();
        let them = user(grantee);
        assert_eq!(
            MachineResource::authorize(&them, Action::Read, &id, &pool).await.unwrap(),
            Decision::Allowed
        );
        for action in [Action::Write, Action::Admin] {
            assert_eq!(
                MachineResource::authorize(&them, action, &id, &pool).await.unwrap(),
                Decision::Denied,
                "a grant must not confer {action:?}"
            );
        }
        assert_eq!(
            MachineResource::authorize(&user(owner), Action::Admin, &id, &pool).await.unwrap(),
            Decision::Allowed
        );
    }

    #[test]
    fn shareable_parses_its_own_share_type_only() {
        for kind in
            [Shareable::Account, Shareable::Machine, Shareable::Dispatcher, Shareable::ContextPack]
        {
            assert_eq!(kind.as_share_type().parse::<Shareable>(), Ok(kind));
        }
        for t in ["", "session", "user", "prompt", "api_key", "Account"] {
            assert!(t.parse::<Shareable>().is_err(), "{t} must not be shareable");
        }
    }

    /// `context_pack` has no table: unknown, and the invalid pool is never touched.
    #[tokio::test]
    async fn shareable_owner_context_pack_is_unknown_without_db() {
        let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
        assert_eq!(
            shareable_owner(Shareable::ContextPack, Uuid::new_v4(), &pool).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn authorize_resource_emits_an_otel_span() {
        use crate::test_support::spans::SpanCapture;
        use crate::test_support::unreachable_pool;

        let capture = SpanCapture::default();
        let _guard = capture.install();
        let uid = Uuid::new_v4();
        let decision = authorize_session_read(&user(uid), "sess-1", &unreachable_pool()).await;
        assert_eq!(decision, Err(StatusCode::INTERNAL_SERVER_ERROR));
        let span = capture.find("authorize_resource").expect("span emitted");
        assert_eq!(span.target, "otel");
        assert_eq!(span.field("code.function.name"), Some("authorize_resource"));
        assert_eq!(span.field("user_id"), Some(uid.to_string().as_str()));
        assert_eq!(span.field("resource_id"), Some("Some(\"sess-1\")"));
    }

    #[test]
    fn shareable_kinds_declare_share_type() {
        assert_eq!(MachineResource::SHARE_TYPE, Some("machine"));
        assert_eq!(SessionResource::SHARE_TYPE, None);
        assert_eq!(UserResource::SHARE_TYPE, None);
    }

    fn holding(scopes: &[Scope]) -> AuthContext {
        let mut ctx = user(Uuid::new_v4());
        ctx.scopes = scopes.iter().copied().collect();
        ctx
    }

    #[test]
    fn reads_need_read_and_writes_need_a_write_class_scope() {
        let read = Authz::Resource(ResourceKind::Session, Action::Read, IdFrom::Path("id"));
        let write = Authz::Resource(ResourceKind::Session, Action::Write, IdFrom::Path("id"));
        let kind = KeyKind::Human;
        for (scopes, reads, writes) in [
            (&[][..], false, false),
            (&[Scope::Enroll], false, false),
            (&[Scope::Spawn], false, false),
            (&[Scope::Read], true, false),
            (&[Scope::Read, Scope::Enroll], true, false),
            (&[Scope::Read, Scope::Spawn], true, true),
            (&[Scope::Read, Scope::Dispatch], true, true),
            (&[Scope::Admin], true, true),
        ] {
            let ctx = holding(scopes);
            assert_eq!(Authz::Authenticated.permits_scopes(&ctx, &kind), reads, "{scopes:?}");
            assert_eq!(read.permits_scopes(&ctx, &kind), reads, "{scopes:?}");
            assert_eq!(write.permits_scopes(&ctx, &kind), writes, "{scopes:?}");
            assert_eq!(Authz::Write.permits_scopes(&ctx, &kind), writes, "{scopes:?}");
            let human = Authz::Human.permits_scopes(&ctx, &kind) && writes;
            assert_eq!(Authz::HumanWrite.permits_scopes(&ctx, &kind), human, "{scopes:?}");
            assert!(!Authz::HumanWrite.permits_scopes(&ctx, &KeyKind::Machine), "{scopes:?}");
        }
        let enroll = holding(&[Scope::Enroll]);
        assert!(
            Authz::Scope(Scope::Enroll).permits_scopes(&enroll, &kind),
            "a named scope suffices"
        );
    }

    #[tokio::test]
    async fn a_scope_denial_never_reaches_the_pool() {
        let write = Authz::Resource(ResourceKind::Session, Action::Write, IdFrom::Path("id"));
        let app = one_route_app(write, Some(user(Uuid::new_v4())));
        assert_eq!(status_of(app, "/r").await, StatusCode::FORBIDDEN);

        let pool = crate::test_support::unreachable_pool();
        assert_eq!(
            authorize_session_write(&user(Uuid::new_v4()), "s-1", &pool).await,
            Err(StatusCode::FORBIDDEN),
            "an in-handler write gate refuses a read-only key before any lookup"
        );
    }

    #[test]
    fn a_refusal_names_what_the_key_lacks() {
        let write = Authz::Resource(ResourceKind::Session, Action::Write, IdFrom::Path("id"));
        let write_scopes = "this key needs the `spawn` or `dispatch` scope";
        let read = "this key needs the `read` scope";
        for (policy, scopes, said) in [
            (Authz::Scope(Scope::Admin), &[Scope::Read][..], "this key needs the `admin` scope"),
            (Authz::Scope(Scope::Spawn), &[Scope::Read], "this key needs the `spawn` scope"),
            (Authz::Write, &[Scope::Read], write_scopes),
            (Authz::HumanWrite, &[Scope::Read], write_scopes),
            (write.clone(), &[Scope::Read], write_scopes),
            (write, &[Scope::Spawn], read),
            (Authz::Authenticated, &[Scope::Enroll], read),
            (Authz::HumanWrite, &[Scope::Admin], read),
        ] {
            let ctx = holding(scopes);
            assert!(!policy.permits_scopes(&ctx, &KeyKind::Human), "{policy:?} {scopes:?}");
            assert_eq!(policy.refusal(&ctx, &KeyKind::Human), said, "{policy:?} {scopes:?}");
        }
        let ctx = holding(&Scope::all());
        for policy in [Authz::Human, Authz::HumanWrite] {
            let said = policy.refusal(&ctx, &KeyKind::Dispatcher);
            assert!(said.starts_with("a person's key is needed"), "{said}");
        }
    }

    #[tokio::test]
    async fn a_scope_refusal_answers_json() {
        use tower::ServiceExt;
        let app = one_route_app(Authz::Scope(Scope::Admin), Some(user(Uuid::new_v4())));
        let request = Request::builder().uri("/r").body(axum::body::Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, serde_json::json!({ "error": "this key needs the `admin` scope" }));
    }

    #[test]
    fn write_policies_document_spawn() {
        let write = Authz::Resource(ResourceKind::Session, Action::Write, IdFrom::Path("id"));
        let read = Authz::Resource(ResourceKind::Session, Action::Read, IdFrom::Path("id"));
        assert_eq!(write.doc_scope(), Scope::Spawn);
        assert_eq!(Authz::Write.doc_scope(), Scope::Spawn);
        assert_eq!(Authz::HumanWrite.doc_scope(), Scope::Spawn);
        assert_eq!(read.doc_scope(), Scope::Read);
        assert_eq!(Authz::Authenticated.doc_scope(), Scope::Read);
    }

    #[tokio::test]
    async fn authenticated_route_allows_real_request() {
        let app = one_route_app(Authz::Authenticated, Some(user(Uuid::new_v4())));
        assert_eq!(status_of(app, "/r").await, StatusCode::OK);
    }

    /// Without a principal the per-route layer rejects with 401.
    #[tokio::test]
    async fn route_without_principal_is_401() {
        let app = one_route_app(Authz::Authenticated, None);
        assert_eq!(status_of(app, "/r").await, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn scope_gate_enforced_through_stack() {
        let denied = one_route_app(Authz::Scope(Scope::Admin), Some(user(Uuid::new_v4())));
        assert_eq!(status_of(denied, "/r").await, StatusCode::FORBIDDEN);

        let allowed = one_route_app(Authz::Scope(Scope::Admin), Some(admin()));
        assert_eq!(status_of(allowed, "/r").await, StatusCode::OK);
    }

    /// A non-admin's `{id}` resolves from the matched route: owned → 200,
    /// other user → 403.
    #[tokio::test]
    async fn resource_route_resolves_id_for_non_admin() {
        use axum::routing::get;

        fn app(ctx: AuthContext) -> Router {
            let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
            let cfg = crate::auth::AuthConfig::new(Vec::new(), pool);
            let policy = Authz::Resource(ResourceKind::User, Action::Read, IdFrom::Path("id"));
            let route = get(|| async { "ok" })
                .route_layer(middleware::from_fn_with_state(Arc::new(policy), enforce_route));
            Router::new().route("/u/{id}", route).layer(middleware::from_fn(
                move |mut req: Request, next: Next| {
                    let ctx = ctx.clone();
                    let cfg = cfg.clone();
                    async move {
                        req.extensions_mut().insert(ctx);
                        req.extensions_mut().insert(cfg);
                        next.run(req).await
                    }
                },
            ))
        }

        let uid = Uuid::new_v4();
        assert_eq!(status_of(app(user(uid)), &format!("/u/{uid}")).await, StatusCode::OK);
        let other = Uuid::new_v4();
        assert_eq!(status_of(app(user(uid)), &format!("/u/{other}")).await, StatusCode::FORBIDDEN);
    }
}
