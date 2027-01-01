//! Child launch assembly shared by execution and workspace hosts.
use crate::child_policy::{Authorized, ChildCount, Usage, release_child};
use crate::context::DispatchCore;
use crate::machine_spawn::MachineAccountContext;
use axum::http::StatusCode;
use cctui_proto::adapter::{AdapterId, PermissionMode, SessionSpec};
use cctui_proto::api::{SpawnCapability, SpawnChildRequest, SpawnChildResponse};
use cctui_server_kernel::accounts_types::AccountRef;
use cctui_server_kernel::error::AppError;
use cctui_server_kernel::isolation;
use uuid::Uuid;
pub const AGENT_PROFILE_ENV: &str = "CCTUI_OPENCODE_AGENT";
fn deny(code: StatusCode, msg: impl Into<String>) -> AppError {
    AppError::new(code, msg)
}

pub trait ChildExecutionContext:
    MachineAccountContext + ChildCount + crate::launch_credentials::LaunchCredentialsContext
{
    fn child_state(&self) -> &impl DispatchCore;
    fn profiles_available(&self) -> bool {
        false
    }
    fn remember_child_context(
        &self,
        parent: &Parent,
        key: &str,
        adapter: &str,
        cwd: Option<&str>,
        request: &SpawnChildRequest,
    ) -> impl std::future::Future<Output = ()> + Send;
    /// The session under `key` starts detached. False when the host has no such
    /// sessions: it then runs as a child, and the caller is told.
    fn remember_detached(
        &self,
        _key: &str,
    ) -> impl std::future::Future<Output = Result<bool, sqlx::Error>> + Send {
        async { Ok(false) }
    }
    /// The room `named` means among those `parent` is in, by id or name.
    fn room_of(
        &self,
        _parent: &Parent,
        _named: &str,
    ) -> impl std::future::Future<Output = Result<Uuid, AppError>> + Send {
        async { Err(deny(StatusCode::BAD_REQUEST, "this server has no rooms")) }
    }
    /// The session under `key` joins `room` once it registers.
    fn remember_room(
        &self,
        _key: &str,
        _room: Uuid,
    ) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send {
        async { Ok(()) }
    }
    fn deliver_child(
        &self,
        parent: &Parent,
        child: Uuid,
        spec: SessionSpec,
    ) -> impl std::future::Future<Output = Result<(), AppError>> + Send;
}
pub use cctui_server_kernel::dispatch_types::{ChildCompletion, Parent};

#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %caller)
)]
pub async fn load_parent(
    state: &impl ChildExecutionContext,
    session_id: &str,
    caller: Uuid,
) -> Result<Parent, AppError> {
    type ParentRow = (Option<Uuid>, Option<String>, Option<Uuid>, Option<String>, Option<String>);
    let row: Option<ParentRow> = sqlx::query_as(concat!(
        "SELECT s.machine_uuid, s.working_dir, s.user_id, s.permission_mode, ",
        cctui_server_kernel::chosen_mode_sql!("s"),
        " FROM sessions s WHERE s.id = $1",
    ))
    .bind(session_id)
    .fetch_optional(state.child_state().pool())
    .await?;
    let Some((machine_uuid, working_dir, user_id, reported, chosen)) = row else {
        return Err(deny(StatusCode::NOT_FOUND, "calling session not found"));
    };
    let (Some(machine_uuid), Some(user_id)) = (machine_uuid, user_id) else {
        return Err(deny(StatusCode::CONFLICT, "calling session has no machine/owner"));
    };
    if user_id != caller {
        return Err(deny(StatusCode::FORBIDDEN, "session belongs to another user"));
    }
    Ok(Parent {
        session_id: session_id.to_owned(),
        machine_uuid,
        working_dir,
        user_id,
        permission_mode: PermissionMode::to_give(chosen.as_deref(), reported.as_deref()),
    })
}

/// Who a child is attributed to: the human who spawned its parent, else the
/// parent's owner. The tree acts for whoever started it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %parent.session_id))]
pub async fn child_spawner(pool: &sqlx::PgPool, parent: &Parent) -> Uuid {
    sqlx::query_scalar::<_, Option<Uuid>>("SELECT spawned_by FROM sessions WHERE id = $1")
        .bind(&parent.session_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .flatten()
        .unwrap_or(parent.user_id)
}

/// The account identity the parent is bound to, resolved so the child can mint
/// its own gateway env under the same account for ITS family (a claude parent
/// spawning an opencode child crosses families).
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn parent_account(
    state: &impl ChildExecutionContext,
    session_id: &str,
) -> Option<AccountRef> {
    let found: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT a.id, a.name FROM session_tokens st \
         JOIN account_providers ap ON ap.id = st.account_id \
         JOIN accounts a ON a.id = ap.account_id \
         WHERE st.session_id = $1 \
         ORDER BY (st.revoked_at IS NULL) DESC, st.created_at DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(state.child_state().pool())
    .await
    .ok()
    .flatten();
    found.map(|(id, name)| AccountRef::picked(id, name))
}

/// The account a parent is bound to and the user it was bound for: a spawn
/// grantee's tree runs on the grantee's accounts even though the machine owner
/// owns the session.
#[derive(Debug, Clone)]
pub struct ParentBinding {
    pub account: AccountRef,
    pub account_user: Uuid,
}

/// `None` for an unbound parent, whose children run unbound too.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %parent_session, user_id = %owner)
)]
pub async fn parent_binding(
    state: &impl ChildExecutionContext,
    parent_session: &str,
    owner: Uuid,
) -> Option<ParentBinding> {
    let account = parent_account(state, parent_session).await?;
    let account_user =
        crate::hooks::DispatchMint::acting_user(state, parent_session, None).await.unwrap_or(owner);
    Some(ParentBinding { account, account_user })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub account: AccountRef,
    /// Set when the parent's account lacked the family and a member of the
    /// parent's pool was elected instead.
    pub pool: Option<Uuid>,
}

fn refuse(
    family: cctui_server_kernel::accounts_types::Family,
    why: std::fmt::Arguments<'_>,
) -> AppError {
    let family = family.label();
    deny(StatusCode::CONFLICT, format!("could not provision the {family} child: {why}"))
}

fn db_error(context: &str, err: &dyn std::fmt::Display) -> AppError {
    tracing::error!("{context}: {err}");
    deny(StatusCode::INTERNAL_SERVER_ERROR, cctui_server_kernel::error::DB_ERROR)
}

/// The account a child in `family` lands on.
///
/// The parent's own when it carries a credential in that family, else a member
/// of the parent's account pool. A child never borrows any other account:
/// outside a pool the spawn is refused.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %parent_session))]
pub async fn child_landing(
    state: &impl ChildExecutionContext,
    parent_session: &str,
    binding: &ParentBinding,
    family: cctui_server_kernel::accounts_types::Family,
    model: Option<&str>,
) -> Result<Landing, AppError> {
    let rows = crate::hooks::DispatchMint::account_provider_rows(
        state,
        binding.account_user,
        &binding.account.key(),
    )
    .await
    .map_err(|e| db_error("spawn-child: reading the parent's account", &e))?;
    let Some(rows) = rows else {
        return Err(refuse(
            family,
            format_args!("the parent's account `{}` no longer exists", binding.account.name),
        ));
    };
    if rows.iter().any(|r| r.family() == family) {
        return Ok(Landing { account: binding.account.clone(), pool: None });
    }
    let (account, label) = (&binding.account.name, family.label());
    let missing = format!("the parent's account `{account}` has no {label} credential");
    let Some(pool_id) = parent_pool_id(state, parent_session).await else {
        return Err(refuse(
            family,
            format_args!("{missing}, and the parent is not bound to an account pool"),
        ));
    };
    match crate::hooks::DispatchAccountResolution::resolve_pool_by_id(
        state,
        binding.account_user,
        family,
        model,
        pool_id,
    )
    .await
    {
        Ok((account, pool)) => Ok(Landing { account, pool: Some(pool) }),
        Err(cctui_server_kernel::accounts_types::ResolveError::Rejected(why)) => {
            Err(refuse(family, format_args!("{missing}, and the parent's pool has none: {why}")))
        }
        Err(cctui_server_kernel::accounts_types::ResolveError::Db) => {
            Err(db_error("spawn-child: electing in the parent's pool", &"resolve failed"))
        }
    }
}

/// `model` as `row` serves it, or `None` when the row's catalog cannot serve
/// it. Never substitutes another model: a fireworks catalog miss is a refusal,
/// not its first entry.
#[must_use]
pub fn servable_model(
    row: &cctui_server_kernel::accounts_types::ProviderRow,
    model: &str,
) -> Option<String> {
    let family = row.family();
    let resolved = cctui_server_kernel::accounts_types::resolve_row_model(row, model, false);
    let serves = cctui_server_kernel::accounts_types::pick::serves_model(
        family,
        row.models.as_ref(),
        row.model_aliases.as_ref(),
        Some(model),
    );
    if family != cctui_server_kernel::accounts_types::Family::Fireworks {
        return serves.then_some(resolved);
    }
    let has_catalog =
        row.models.as_ref().and_then(serde_json::Value::as_array).is_some_and(|a| !a.is_empty());
    if !has_catalog {
        return Some(resolved);
    }
    cctui_server_kernel::accounts_types::resolve_exact_catalog_model(row.models.as_ref(), &resolved)
}

/// The model the child runs on `account`. A requested model the account cannot
/// serve is refused; only an adapter that needs a model and was given none gets
/// the account's default.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %account_user, adapter = adapter)
)]
async fn child_model(
    state: &impl ChildExecutionContext,
    account_user: Uuid,
    account: &AccountRef,
    family: cctui_server_kernel::accounts_types::Family,
    adapter: &str,
    wanted: Option<&str>,
) -> Result<Option<String>, AppError> {
    let Some(wanted) = wanted else {
        if !cctui_proto::adapter::needs_model(adapter) {
            return Ok(None);
        }
        let resolved = crate::hooks::DispatchMint::resolve_account_model(
            state,
            account_user,
            &account.key(),
            family,
            "",
        )
        .await;
        return Ok((!resolved.is_empty()).then_some(resolved));
    };
    let rows =
        crate::hooks::DispatchMint::account_provider_rows(state, account_user, &account.key())
            .await
            .map_err(|e| db_error("spawn-child: reading the child's account", &e))?
            .unwrap_or_default();
    let Some(row) = rows.iter().find(|r| r.family() == family) else {
        return Ok(Some(wanted.to_owned()));
    };
    let flipped = crate::hooks::DispatchMint::flip_model_redirect(
        state,
        account_user,
        row.id,
        family,
        wanted,
    )
    .await;
    servable_model(row, &flipped).map(Some).ok_or_else(|| {
        deny(
            StatusCode::BAD_REQUEST,
            format!(
                "the account `{}` cannot serve model {wanted:?} for the {adapter} child: \
                 its {} catalog does not list it",
                account.name,
                family.label()
            ),
        )
    })
}

/// Mint the child's gateway env and resolve its model on the account it lands
/// on (see [`child_landing`]). A child of an unbound parent is unbound too
/// (empty env, model as requested).
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %parent.session_id, adapter = adapter, child_key = child_key)
)]
pub async fn child_account_env(
    state: &impl ChildExecutionContext,
    parent: &Parent,
    adapter: &str,
    family: cctui_server_kernel::accounts_types::Family,
    requested_model: Option<&str>,
    child_key: &str,
) -> Result<(std::collections::BTreeMap<String, String>, Option<String>), AppError> {
    let wanted = requested_model.map(str::trim).filter(|m| !m.is_empty()).map(str::to_owned);
    let Some(binding) = parent_binding(state, &parent.session_id, parent.user_id).await else {
        return Ok((std::collections::BTreeMap::new(), wanted));
    };
    let landing =
        child_landing(state, &parent.session_id, &binding, family, wanted.as_deref()).await?;
    let model = child_model(
        state,
        binding.account_user,
        &landing.account,
        family,
        adapter,
        wanted.as_deref(),
    )
    .await?;
    let env = crate::hooks::DispatchMint::mint_session_env(
        state,
        binding.account_user,
        &landing.account.key(),
        family,
        child_key,
    )
    .await
    .map_err(|e| match e {
        cctui_server_kernel::accounts_types::MintSessionEnvError::NoAccount => {
            refuse(family, format_args!("the account `{}` no longer exists", landing.account.name))
        }
        cctui_server_kernel::accounts_types::MintSessionEnvError::NoProviderForFamily(f) => refuse(
            family,
            format_args!("the account `{}` has no {} credential", landing.account.name, f.label()),
        ),
        cctui_server_kernel::accounts_types::MintSessionEnvError::Db(err) => {
            db_error("spawn-child: minting the child's gateway env", &err)
        }
    })?;
    if let Some(pool_id) = landing.pool {
        crate::hooks::DispatchAccountResolution::stamp_pool(state, child_key, pool_id).await;
    }
    tracing::info!(
        parent = %parent.session_id, child = %child_key, family = family.label(),
        parent_account = %binding.account.name, account = %landing.account.name, pool = ?landing.pool,
        "spawn-child: child bound"
    );
    Ok((env, model))
}

/// The pool the parent's live gateway binding was stamped with, if any.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn parent_pool_id(state: &impl ChildExecutionContext, session_id: &str) -> Option<Uuid> {
    let row: Option<(Option<Uuid>,)> = sqlx::query_as(
        "SELECT pool_id FROM session_tokens \
         WHERE session_id = $1 AND revoked_at IS NULL \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(state.child_state().pool())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!(%session_id, error = %e, "reading the parent's pool failed");
        None
    });
    row.and_then(|r| r.0)
}

/// The caller's capability, by the same rule as the launch pull that showed it
/// the tool: a session advertised `CctuiAgent` is never refused for lacking a
/// capability. A DB error denies rather than grants.
pub async fn capability_for(
    state: &impl ChildExecutionContext,
    session_id: &str,
) -> Option<SpawnCapability> {
    crate::launch_credentials::spawn_capability_for(state, session_id).await
}

/// A child never self-selects Fast: it inherits the bound account's default,
/// else the standard tier.
#[tracing::instrument(target = "otel", skip_all, fields(child_key = child_key))]
async fn child_service_tier(
    state: &impl ChildExecutionContext,
    family: cctui_server_kernel::accounts_types::Family,
    child_key: &str,
) -> Option<String> {
    if family != cctui_server_kernel::accounts_types::Family::Openai {
        return None;
    }
    let account_settings =
        crate::hooks::DispatchMint::resolve_session_settings(state, child_key).await;
    Some(cctui_server_kernel::execution_settings::resolve_service_tier(
        None,
        account_settings.as_ref(),
    ))
}

#[tracing::instrument(target = "otel", skip_all, fields(child_key = child_key))]
async fn record_child_cwd(pool: &sqlx::PgPool, child_key: &str, cwd: Option<&str>) {
    let Some(cwd) = cwd else { return };
    if let Err(e) = cctui_server_kernel::store::tokens::record_spawn_cwd(pool, child_key, cwd).await
    {
        tracing::warn!(child = %child_key, "recording the child's spawn cwd: {e}");
    }
}

struct ChildLaunch {
    cwd: Option<String>,
    model: Option<String>,
    service_tier: Option<String>,
    env: std::collections::BTreeMap<String, String>,
    hook_policy: cctui_proto::hook_policy::HookPolicy,
}

fn child_spec(
    parent_id: &str,
    req: &SpawnChildRequest,
    authorized: &Authorized,
    launch: ChildLaunch,
) -> SessionSpec {
    SessionSpec {
        adapter_id: AdapterId::new(&authorized.adapter),
        working_dir: launch.cwd,
        prompt: Some(req.prompt.clone()),
        name: req.name.clone().filter(|n| !n.trim().is_empty()),
        permission_mode: Some(authorized.permission_mode),
        effort: authorized.effort.clone(),
        model: launch.model,
        service_tier: launch.service_tier,
        env: launch.env,
        bootstrap: serde_json::Value::Null,
        parent_local_id: Some(parent_id.to_owned()),
        hook_policy: Some(launch.hook_policy),
    }
}

/// Reserve the start of a session of the person's own under the limits its
/// starter has for children.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id, user_id = %caller))]
pub async fn reserve_start(
    state: &impl ChildExecutionContext,
    caller: Uuid,
    session_id: &str,
    req: &SpawnChildRequest,
    key: Uuid,
) -> Result<SpawnCapability, AppError> {
    let parent = load_parent(state, session_id, caller).await?;
    let cap = capability_for(state, session_id).await;
    let usage = Usage { parent_mode: parent.permission_mode, ..Usage::default() };
    let (_, limits) = crate::child_policy::reserve_child(
        state,
        state.child_state().pool(),
        session_id,
        cap.as_ref(),
        req,
        usage,
        &key.to_string(),
    )
    .await?;
    Ok(limits)
}

/// Prepare and deliver a child under its parent's existing capability.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %caller, adapter = %req.adapter)
)]
pub async fn spawn_child(
    state: &impl ChildExecutionContext,
    caller: Uuid,
    session_id: &str,
    req: &SpawnChildRequest,
) -> Result<SpawnChildResponse, AppError> {
    if req.agent_profile.as_deref().is_some_and(|p| !p.trim().is_empty())
        && !state.profiles_available()
    {
        return Err(deny(
            StatusCode::BAD_REQUEST,
            "workspace agent profiles are unavailable in the automation distribution",
        ));
    }
    let parent = load_parent(state, session_id, caller).await?;
    let room = room_to_start_in(state, &parent, req).await?;
    if req.detached {
        refuse_detached_here(state.child_state().pool(), parent.machine_uuid).await?;
    }
    let hook_policy = crate::hooks::DispatchAccountStore::for_child(
        state,
        &parent.session_id,
        req.hook_rules.clone(),
    )
    .await?;

    let cap = capability_for(state, session_id).await;
    let usage = Usage { parent_mode: parent.permission_mode, ..Usage::default() };
    let child_id =
        req.call_id.map_or_else(Uuid::new_v4, |c| SpawnChildRequest::child_of(session_id, c));
    let child_key = child_id.to_string();
    if let Some(started) = started_before(state, cap.as_ref(), req, child_id).await? {
        return Ok(started);
    }
    // Persisted before the frame: the child pulls its gateway env the moment it
    // launches, and a missing row there would hand it the unclamped default.
    let (authorized, _) = crate::child_policy::reserve_child(
        state,
        state.child_state().pool(),
        session_id,
        cap.as_ref(),
        req,
        usage,
        &child_key,
    )
    .await?;
    let family =
        match cctui_server_kernel::accounts_types::Family::from_adapter(&authorized.adapter) {
            Ok(f) => f,
            Err(e) => {
                release_child(state.child_state().pool(), &child_key).await;
                return Err(deny(StatusCode::BAD_REQUEST, e.to_string()));
            }
        };
    let (mut env, model) = match child_account_env(
        state,
        &parent,
        &authorized.adapter,
        family,
        req.model.as_deref(),
        &child_key,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            release_child(state.child_state().pool(), &child_key).await;
            return Err(e);
        }
    };
    if let Some(profile) = req.agent_profile.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        env.insert(AGENT_PROFILE_ENV.to_owned(), profile.to_owned());
    }

    let service_tier = child_service_tier(state, family, &child_key).await;
    let child_cwd =
        req.cwd.clone().filter(|c| !c.trim().is_empty()).or_else(|| parent.working_dir.clone());
    state
        .remember_child_context(&parent, &child_key, &authorized.adapter, child_cwd.as_deref(), req)
        .await;
    record_child_cwd(state.child_state().pool(), &child_key, child_cwd.as_deref()).await;
    let detached = match settle_start(state, req, room, &child_key).await {
        Ok(detached) => detached,
        Err(e) => {
            release_child(state.child_state().pool(), &child_key).await;
            return Err(e.into());
        }
    };
    let spec = child_spec(
        &parent.session_id,
        req,
        &authorized,
        ChildLaunch { cwd: child_cwd, model, service_tier, env, hook_policy },
    );
    if let Err(err) = state.deliver_child(&parent, child_id, spec).await {
        return Err(undelivered(state.child_state().pool(), &child_key, err).await);
    }

    hold_to_budget(state, &child_key, authorized.budget_usd);
    tracing::info!(
        parent = %session_id,
        child = %child_key,
        adapter = %authorized.adapter,
        budget = ?authorized.budget_usd,
        detached,
        "CctuiAgent child spawned",
    );
    Ok(SpawnChildResponse { session_id: child_key, budget_usd: authorized.budget_usd, detached })
}

/// The child's dollar budget is session-scoped, so it rides the in-memory
/// per-session map the gateway overlays onto the account's soft limits.
fn hold_to_budget(state: &impl ChildExecutionContext, child_key: &str, budget_usd: Option<f64>) {
    if let Some(budget) = budget_usd {
        state.child_state().session_usd_budgets().insert(child_key.to_owned(), budget);
    }
}

const STILL_STARTING: &str = "the child of this call is still being started";

/// How long a reservation without a launch may belong to a request that is
/// still running. After that its server died before it launched anything.
const RESERVING_SECS: i64 = 20;

fn is_duplicate(err: &AppError) -> bool {
    matches!(err, AppError::Db(db) if db.as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_unique_violation))
}

/// Two repeats of one call can race to the launch. The loser leaves the
/// reservation to the winner.
async fn undelivered(pool: &sqlx::PgPool, child_key: &str, err: AppError) -> AppError {
    if is_duplicate(&err) {
        return deny(StatusCode::TOO_EARLY, STILL_STARTING);
    }
    release_child(pool, child_key).await;
    err
}

/// What a repeated call is told: the child it already started, why that one
/// did not start, or to ask again. `None` when nothing was launched yet.
#[tracing::instrument(target = "otel", skip_all, fields(child = %child))]
async fn started_before(
    state: &impl ChildExecutionContext,
    cap: Option<&SpawnCapability>,
    req: &SpawnChildRequest,
    child: Uuid,
) -> Result<Option<SpawnChildResponse>, AppError> {
    if req.call_id.is_none() {
        return Ok(None);
    }
    let pool = state.child_state().pool();
    let key = child.to_string();
    let reserved: Option<(f64, bool)> = sqlx::query_as(
        "SELECT budget_usd, created_at > now() - $2::bigint * interval '1 second' \
           FROM spawn_tree_grants WHERE child_id = $1",
    )
    .bind(&key)
    .bind(RESERVING_SECS)
    .fetch_optional(pool)
    .await?;
    let Some(launch) = crate::machine_launches::find(pool, &key, None).await? else {
        return match reserved {
            Some((_, true)) => Err(deny(StatusCode::TOO_EARLY, STILL_STARTING)),
            Some((_, false)) => {
                release_child(pool, &key).await;
                Ok(None)
            }
            None => Ok(None),
        };
    };
    match launch.state.as_str() {
        "prepared" => Err(deny(StatusCode::TOO_EARLY, STILL_STARTING)),
        "refused" | "delivery_failed" => {
            let why = launch.detail.unwrap_or_else(|| "the child did not start".to_owned());
            Err(deny(StatusCode::SERVICE_UNAVAILABLE, why))
        }
        _ => {
            let in_a_budgeted_tree = cap.is_some_and(|c| c.max_tree_budget_usd.is_some());
            let budget_usd = if in_a_budgeted_tree {
                reserved.map(|(granted, _)| granted)
            } else {
                req.budget_usd.or_else(|| cap.and_then(|c| c.max_budget_usd))
            };
            hold_to_budget(state, &key, budget_usd);
            let detached = req.detached && state.remember_detached(&key).await?;
            tracing::info!(child = %key, "repeated CctuiAgent call answered with its child");
            Ok(Some(SpawnChildResponse { session_id: key, budget_usd, detached }))
        }
    }
}

async fn room_to_start_in(
    state: &impl ChildExecutionContext,
    parent: &Parent,
    req: &SpawnChildRequest,
) -> Result<Option<Uuid>, AppError> {
    match req.room.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        Some(named) => state.room_of(parent, named).await.map(Some),
        None => Ok(None),
    }
}

/// What the child is once it registers: in a room, detached. Whether it is
/// detached.
async fn settle_start(
    state: &impl ChildExecutionContext,
    req: &SpawnChildRequest,
    room: Option<Uuid>,
    child_key: &str,
) -> Result<bool, sqlx::Error> {
    if let Some(room) = room {
        state.remember_room(child_key, room).await?;
    }
    if req.detached { state.remember_detached(child_key).await } else { Ok(false) }
}

async fn refuse_detached_here(pool: &sqlx::PgPool, machine: Uuid) -> Result<(), AppError> {
    let short_lived: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM machines \
          WHERE id = $1 AND kind IN ('dispatch', 'ephemeral'))",
    )
    .bind(machine)
    .fetch_one(pool)
    .await?;
    if short_lived {
        return Err(deny(
            StatusCode::CONFLICT,
            "this session runs on a dispatched machine: a detached session would end with it. \
             Spawn an ordinary child instead.",
        ));
    }
    Ok(())
}

/// `/compact` and the like: the harness only runs one its message begins with, so
/// it goes out bare, with whatever follows it.
fn is_slash_command(prompt: &str) -> bool {
    let Some(command) = prompt.trim().strip_prefix('/') else { return false };
    let name = command.split_whitespace().next().unwrap_or_default();
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
}

/// Whether the child waits at a prompt that a bare text would answer or close.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %child))]
async fn asks_the_user(pool: &sqlx::PgPool, child: &str) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM open_prompts WHERE session_id = $1)")
        .bind(child)
        .fetch_one(pool)
        .await?)
}

/// The parent's words in the envelope every message between sessions has, so
/// that nobody takes them for the user's, and a daemon keeps them away from a
/// question that waits for the user.
async fn from_parent(pool: &sqlx::PgPool, parent: &str, prompt: &str) -> Result<String, AppError> {
    use cctui_proto::injected::PEER_MESSAGE;
    use cctui_server_kernel::peer_session::{load_node, parent_envelope};
    // Refused, not rewritten: the parent's daemon looks for the prompt as it was sent.
    if prompt.to_ascii_lowercase().contains(&format!("</{PEER_MESSAGE}")) {
        return Err(deny(
            StatusCode::BAD_REQUEST,
            format!(
                "prompt must not contain </{PEER_MESSAGE}>: it would end the envelope your \
                 words travel in. Quote it differently (e.g. without the angle bracket)."
            ),
        ));
    }
    let sender = load_node(pool, parent)
        .await?
        .ok_or_else(|| deny(StatusCode::NOT_FOUND, "calling session not found"))?;
    Ok(parent_envelope(&sender, prompt))
}

/// Relay a follow-up only to a direct child owned by the parent's owner. Whether
/// the child has a prompt open, which the follow-up may have to wait behind.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session_id, user_id = %caller)
)]
pub async fn message_child(
    state: &impl ChildExecutionContext,
    caller: Uuid,
    session_id: &str,
    req: &cctui_proto::api::MessageChildRequest,
) -> Result<bool, AppError> {
    let parent = load_parent(state, session_id, caller).await?;
    if req.prompt.trim().is_empty() {
        return Err(deny(StatusCode::BAD_REQUEST, "prompt is required"));
    }
    let child = req.session_id.trim();
    if child.is_empty() {
        return Err(deny(StatusCode::BAD_REQUEST, "session_id is required"));
    }
    resolve_child_adapter(state.child_state().pool(), caller, &parent, child).await?;
    let pool = state.child_state().pool();
    let asks = asks_the_user(pool, child).await?;
    let text = if is_slash_command(&req.prompt) && !asks {
        req.prompt.clone()
    } else {
        from_parent(pool, session_id, &req.prompt).await?
    };
    cctui_server_kernel::bus::dispatch_session(
        state.child_state().pool(),
        state.child_state().bus(),
        child,
        cctui_proto::adapter::AdapterCommand::SendMessage {
            local_id: child.to_owned(),
            text,
            message_id: req.call_id,
        },
    )
    .await
    .map_err(|err| {
        deny(StatusCode::SERVICE_UNAVAILABLE, format!("could not reach the daemon: {err}"))
    })?;
    tracing::info!(parent = %session_id, %child, "CctuiAgent follow-up relayed");
    Ok(asks)
}

/// Validate direct-child ownership and adapter availability before delivery.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %caller, session_id = %parent.session_id, child = child)
)]
pub async fn resolve_child_adapter(
    pool: &sqlx::PgPool,
    caller: Uuid,
    parent: &Parent,
    child: &str,
) -> Result<String, AppError> {
    type ChildRow = (Option<String>, Option<Uuid>, Option<String>, bool, bool);
    let row: Option<ChildRow> = sqlx::query_as(
        "SELECT parent_id, machine_uuid, adapter_id, \
                COALESCE(metadata->>'relation', '') = 'detached', status = 'archived' \
           FROM sessions WHERE id = $1 AND user_id = $2",
    )
    .bind(child)
    .bind(caller)
    .fetch_optional(pool)
    .await?;
    let Some((child_parent, child_machine, adapter_id, detached, archived)) = row else {
        return Err(deny(StatusCode::NOT_FOUND, "child session not found"));
    };
    if child_parent.as_deref() != Some(parent.session_id.as_str()) {
        return Err(deny(StatusCode::FORBIDDEN, "session is not a child of this session"));
    }
    if detached {
        return Err(deny(
            StatusCode::CONFLICT,
            "the session is detached: it is the user's own now. Use CctuiSend to talk to it and \
             CctuiHistory to read it.",
        ));
    }
    if archived {
        return Err(deny(
            StatusCode::CONFLICT,
            "the child is archived and takes no more prompts. Start a new child and give it what \
             it needs (CctuiHistory still reads the old one), or ask the user for a follow-up of \
             the archived session, which carries its conversation along.",
        ));
    }
    if child_machine.is_none() {
        return Err(deny(StatusCode::CONFLICT, "child session has no machine"));
    }
    isolation::refuse_apart(pool, Some(parent.machine_uuid), child_machine).await?;
    adapter_id
        .filter(|a| !a.is_empty())
        .ok_or_else(|| deny(StatusCode::CONFLICT, "child session has no adapter"))
}

/// A completion becomes a turn in the parent, so it is capped like one.
pub const MAX_COMPLETION_BYTES: usize = 64 * 1024;

async fn is_detached(pool: &sqlx::PgPool, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions \
          WHERE id = $1 AND metadata->>'relation' = 'detached')",
    )
    .bind(id)
    .fetch_one(pool)
    .await
}

/// The newest open session at the end of the follow-ups of a closed one: a
/// result that is ready while its parent is being replaced goes there.
async fn live_follow_up(pool: &sqlx::PgPool, id: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH RECURSIVE line AS ( \
             SELECT id, 0 AS n FROM sessions WHERE id = $1 \
             UNION ALL \
             SELECT f.id, line.n + 1 FROM line JOIN sessions f ON f.parent_id = line.id \
              WHERE f.metadata->>'relation' = 'followup' AND line.n < 50) \
         SELECT s.id FROM line JOIN sessions s ON s.id = line.id \
          WHERE line.n > 0 AND s.status NOT IN ('archived', 'ended', 'failed') \
          ORDER BY line.n DESC, s.registered_at DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Deliver a bounded, neutralized completion only to an owned live parent.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %caller, child_id = child_id))]
pub async fn deliver_completion(
    state: &impl ChildExecutionContext,
    caller: Uuid,
    child_id: &str,
    text: &str,
) -> Result<String, AppError> {
    use cctui_server_kernel::peer_session::{Delivery, deliver, envelope};
    let body = text.trim();
    if body.is_empty() {
        return Err(deny(StatusCode::BAD_REQUEST, "text is required"));
    }
    if body.len() > MAX_COMPLETION_BYTES {
        return Err(deny(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("completion is {} bytes; the cap is {MAX_COMPLETION_BYTES}", body.len()),
        ));
    }
    let owned = |node: Option<cctui_server_kernel::peer_session::SessionNode>| {
        node.filter(|n| n.user_id == Some(caller))
    };
    let child = owned(
        cctui_server_kernel::peer_session::load_node(state.child_state().pool(), child_id).await?,
    )
    .ok_or_else(|| deny(StatusCode::NOT_FOUND, "child session not found"))?;
    let Some(parent_id) = child.parent_id.as_deref() else {
        return Err(deny(StatusCode::CONFLICT, "session has no parent to report to"));
    };
    if is_detached(state.child_state().pool(), child_id).await? {
        return Err(deny(StatusCode::CONFLICT, "the session is detached and reports to nobody"));
    }
    let pool = state.child_state().pool();
    let mut parent = cctui_server_kernel::peer_session::load_node(pool, parent_id).await?;
    if parent.as_ref().is_some_and(|p| !p.is_live())
        && let Some(heir) = live_follow_up(pool, parent_id).await?
    {
        parent = cctui_server_kernel::peer_session::load_node(pool, &heir).await?;
    }
    let parent =
        owned(parent).ok_or_else(|| deny(StatusCode::NOT_FOUND, "parent session not found"))?;
    if !parent.is_live() {
        return Err(deny(
            StatusCode::CONFLICT,
            format!("parent session {} is {}", parent.id, parent.state()),
        ));
    }
    isolation::refuse_apart(pool, child.machine_uuid, parent.machine_uuid).await?;
    let turn = envelope(&child, &cctui_server_kernel::envelope_guard::neutralize(body));
    match deliver(
        state.child_state().pool(),
        state.child_state().bus(),
        &parent.id,
        parent.state(),
        turn,
    )
    .await
    {
        Delivery::Delivered => {}
        outcome => {
            return Err(deny(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("could not deliver to {}: {}", parent.id, outcome.as_str()),
            ));
        }
    }
    tracing::info!(
        child = %child.id,
        parent = %parent.id,
        "CctuiAgent child completion delivered to the parent",
    );
    Ok(parent.id)
}

/// Host-specific archival side effects after common tree authorization.
pub trait ChildArchiveContext: ChildExecutionContext {
    fn archive_child_tree(
        &self,
        owner: Uuid,
        actor: &str,
        target: &str,
    ) -> impl std::future::Future<Output = Result<bool, sqlx::Error>> + Send;
    fn archive_slots_used(
        &self,
        parent: &str,
    ) -> impl std::future::Future<Output = Result<u32, sqlx::Error>> + Send;
}

/// Archive an owned descendant while retaining historical tree spending.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %caller, session_id = %session_id, target_session = target)
)]
pub async fn archive_descendant(
    state: &impl ChildArchiveContext,
    caller: Uuid,
    session_id: &str,
    target: &str,
) -> Result<cctui_proto::api::ArchiveChildResponse, AppError> {
    if target.is_empty() {
        return Err(deny(StatusCode::BAD_REQUEST, "session_id is required"));
    }
    ensure_descendant(state.child_state().pool(), caller, session_id, target).await?;
    let mut swept: Vec<String> =
        cctui_server_kernel::store::sessions::descendants(state.child_state().pool(), target)
            .await?
            .into_iter()
            .map(|c| c.id)
            .collect();
    swept.push(target.to_owned());
    isolation::refuse_apart_sessions(state.child_state().pool(), session_id, &swept).await?;
    if !state.archive_child_tree(caller, session_id, target).await? {
        return Err(deny(
            StatusCode::CONFLICT,
            format!(
                "session {target} is pinned by the user; ask them to unpin or archive it \
                 themselves"
            ),
        ));
    }
    let archived: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM sessions WHERE id = ANY($1) AND user_id = $2 AND status = 'archived' ORDER BY id",
    )
    .bind(&swept)
    .bind(caller)
    .fetch_all(state.child_state().pool())
    .await?;
    let max_children = capability_for(state, session_id).await.and_then(|c| c.max_children);
    let children_used = state.archive_slots_used(session_id).await?;
    tracing::info!(
        parent = %session_id,
        child = %target,
        archived = archived.len(),
        "CctuiAgentArchive released a child",
    );
    Ok(cctui_proto::api::ArchiveChildResponse { archived, children_used, max_children })
}

async fn started_detached(
    pool: &sqlx::PgPool,
    parent: &str,
    target: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions \
          WHERE id = $1 AND parent_id = $2 AND metadata->>'relation' = 'detached')",
    )
    .bind(target)
    .bind(parent)
    .fetch_one(pool)
    .await
}

/// Refuse targets outside the caller's owned descendant tree.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(user_id = %caller, parent = parent, target_session = target)
)]
pub async fn ensure_descendant(
    pool: &sqlx::PgPool,
    caller: Uuid,
    parent: &str,
    target: &str,
) -> Result<(), AppError> {
    let in_tree = cctui_server_kernel::store::sessions::descendants(pool, parent)
        .await?
        .iter()
        .any(|c| c.id == target);
    let owner: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(target)
            .fetch_optional(pool)
            .await?;
    let own = owner == Some(Some(caller));
    if in_tree && own {
        Ok(())
    } else if own && started_detached(pool, parent, target).await? {
        Err(deny(StatusCode::CONFLICT, "the session is detached: only the user archives it"))
    } else {
        Err(deny(StatusCode::NOT_FOUND, "no such session below this one"))
    }
}

#[cfg(test)]
mod tests {
    use super::{Authorized, ChildLaunch, child_spec, servable_model};
    use cctui_proto::adapter::PermissionMode;
    use cctui_proto::api::SpawnChildRequest;
    use cctui_server_kernel::accounts_types::ProviderRow;
    use serde_json::json;

    fn row(
        provider: &str,
        models: Option<serde_json::Value>,
        aliases: Option<serde_json::Value>,
    ) -> ProviderRow {
        ProviderRow {
            id: uuid::Uuid::nil(),
            provider: provider.to_owned(),
            model_aliases: aliases,
            models,
        }
    }

    fn kimi_catalog() -> serde_json::Value {
        json!([
            { "model": "accounts/fireworks/models/kimi-k3", "label": "kimi-k3" },
            { "model": "accounts/fireworks/models/glm-5", "label": "glm-5" },
        ])
    }

    #[test]
    fn a_fireworks_catalog_miss_is_refused_not_swapped_for_its_first_entry() {
        let fireworks = row("fireworks", Some(kimi_catalog()), None);
        assert_eq!(servable_model(&fireworks, "gpt-5.5"), None);
    }

    #[test]
    fn a_fireworks_model_resolves_by_label_id_or_alias() {
        let fireworks = row("fireworks", Some(kimi_catalog()), Some(json!({ "fast": "glm-5" })));
        assert_eq!(
            servable_model(&fireworks, "kimi-k3").as_deref(),
            Some("accounts/fireworks/models/kimi-k3")
        );
        assert_eq!(
            servable_model(&fireworks, "accounts/fireworks/models/glm-5").as_deref(),
            Some("accounts/fireworks/models/glm-5")
        );
        assert_eq!(
            servable_model(&fireworks, "fast").as_deref(),
            Some("accounts/fireworks/models/glm-5")
        );
    }

    #[test]
    fn a_row_without_a_catalog_serves_the_requested_model() {
        assert_eq!(servable_model(&row("fireworks", None, None), "x").as_deref(), Some("x"));
        assert_eq!(
            servable_model(&row("openai", None, None), "gpt-5.5").as_deref(),
            Some("gpt-5.5")
        );
    }

    #[test]
    fn a_closed_anthropic_catalog_refuses_what_it_does_not_list() {
        let local = row("anthropic", Some(json!([{ "model": "qwen-coder" }])), None);
        assert_eq!(servable_model(&local, "claude-opus-5-5"), None);
        assert_eq!(servable_model(&local, "qwen-coder").as_deref(), Some("qwen-coder"));
    }

    #[test]
    fn an_anthropic_alias_is_applied_to_the_served_model() {
        let aliased = row("anthropic", None, Some(json!({ "opus": "claude-opus-5-5" })));
        assert_eq!(servable_model(&aliased, "opus").as_deref(), Some("claude-opus-5-5"));
    }

    #[test]
    fn the_authorized_effort_reaches_the_childs_spawn_spec() {
        let req = SpawnChildRequest {
            adapter: "codex".into(),
            prompt: "go".into(),
            effort: Some("High".into()),
            ..SpawnChildRequest::default()
        };
        let authorized = Authorized {
            adapter: "codex".into(),
            budget_usd: None,
            permission_mode: PermissionMode::Ask,
            effort: Some("high".into()),
        };
        let launch = || ChildLaunch {
            cwd: Some("/w".into()),
            model: Some("gpt-5.6-sol".into()),
            service_tier: None,
            env: std::collections::BTreeMap::new(),
            hook_policy: cctui_proto::hook_policy::HookPolicy::default(),
        };
        let spec = child_spec("parent-1", &req, &authorized, launch());
        assert_eq!(spec.effort.as_deref(), Some("high"));
        assert_eq!(spec.model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(spec.parent_local_id.as_deref(), Some("parent-1"));
        let unset = Authorized { effort: None, ..authorized };
        assert!(child_spec("parent-1", &req, &unset, launch()).effort.is_none());
    }
}
