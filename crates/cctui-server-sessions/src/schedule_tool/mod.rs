//! `POST /api/v1/daemon/sessions/{id}/schedule`: the `CctuiSchedule` tool.
//!
//! The daemon relays the call with its machine key; the session's owner is the
//! person whose schedules (presets) are read and changed. A schedule outlives
//! its session and starts new ones for weeks, so a change is only [`proposed`]
//! to the person, unless they let their sessions do without.
//!
//! [`proposed`]: proposals::propose

pub mod proposals;
mod times;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use cctui_proto::adapter::PermissionMode;
use cctui_proto::api::presets::{
    LaunchPreset, LaunchPresetRequest, ScheduleToolRequest, ScheduleToolResponse, SpawnTemplate,
};
use cctui_proto::api::{SpawnChildRequest, SpawnRequest};
use cctui_proto::features::Feature;
use cctui_proto::hook_policy::{HookRule, no_direct_harness_rule};
use cctui_server_kernel::isolation;
use cctui_server_kernel::store::spawn_capabilities;
use chrono::{DateTime, NaiveDateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use crate::auth::{AuthContext, Scope};
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::inbox::queued::{OWNER_GONE, acting_as};
use crate::presets::{Target, ValidPreset, store, tz};
use crate::routes::context_tool::calling_owner;
use proposals::Change;

/// `user_settings.data`: a change applies without the person's approval.
pub const SETTING_KEY: &str = "schedulesWithoutAsking";

/// Short enough to be read in full on the card that asks for approval.
const MAX_PROMPT_CHARS: usize = 8000;

const READ_ONLY: &str = "this session was started by another session, a dispatcher or a client \
     key: it may list and show schedules, not change or run them. Tell the one who started you \
     what you would schedule.";
const LOST_GUARDS: &str = "this session runs under hook rules or auto mode rules that the \
     schedule would start without. Use a schedule with the same account and profile, or ask the \
     person to make it on the Schedules page.";

type ApiResult<T> = Result<T, AppError>;

fn bad(msg: impl Into<String>) -> AppError {
    AppError::bad_request(msg)
}

fn given(field: Option<&String>) -> Option<String> {
    field.map(|v| v.trim()).filter(|v| !v.is_empty()).map(str::to_owned)
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn schedule_tool<S: SessionsContext>(
    State(state): State<S>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    Json(req): Json<ScheduleToolRequest>,
) -> ApiResult<Json<ScheduleToolResponse>> {
    let owner = calling_owner(&state, &headers, &session_id).await?;
    let says = |text| Ok(Json(ScheduleToolResponse { text, item: None }));
    let home = machine_of(state.pool(), &session_id).await?;
    let own_work = is_the_persons(state.pool(), &session_id).await?;
    match req.action.as_str() {
        "list" => return says(list(state.pool(), owner, home, own_work).await?),
        "show" => {
            let preset = named(state.pool(), owner, home, &req).await?;
            return says(show(state.pool(), &preset, own_work).await?);
        }
        _ if !own_work => return Err(AppError::forbidden(READ_ONLY)),
        _ => {}
    }
    let caller = Caller::load(&state, owner, &session_id).await?;
    let change = match req.action.as_str() {
        "run_now" => return says(run_now(&state, &caller, &req).await?),
        "once" => return says(once(&state, &caller, &req).await?),
        "create" => Change::Create { preset: Box::new(created(&state, &caller, &req).await?) },
        "update" => updated(&state, &caller, &req).await?,
        "resume" => {
            let now = named(state.pool(), owner, home, &req).await?;
            let preset = LaunchPresetRequest { enabled: Some(true), ..request_of(&now) };
            Change::Update { id: now.id, seen: now.updated_at, preset: Box::new(preset) }
        }
        "pause" => {
            let now = named(state.pool(), owner, home, &req).await?;
            Change::Pause { id: now.id, seen: now.updated_at }
        }
        "delete" => {
            let now = named(state.pool(), owner, home, &req).await?;
            Change::Delete { id: now.id, seen: now.updated_at }
        }
        _ => {
            return Err(bad("action must be list, show, create, update, delete, pause, resume, \
                            run_now or once"));
        }
    };
    if !change.always_asks(state.pool(), owner).await?
        && applies_at_once(state.pool(), owner).await?
    {
        return says(change.apply(&state, &caller).await?);
    }
    proposals::propose(&state, &caller, &change).await.map(Json)
}

/// Whether `session_id` is the person's own work: neither a child, nor
/// dispatched, nor started with a client key, nor a fork or follow-up of one
/// that is. A detached child counts as a child, and so does what `once`
/// started: an agent wrote its prompt.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn is_the_persons(pool: &PgPool, session_id: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "WITH RECURSIVE line AS ( \
             SELECT id, parent_id, machine_uuid, 1 AS n, \
                    COALESCE(metadata->>'relation', '') IN ('fork', 'followup') AS goes_on \
               FROM sessions WHERE id = $1 \
             UNION ALL \
             SELECT p.id, p.parent_id, p.machine_uuid, line.n + 1, \
                    COALESCE(p.metadata->>'relation', '') IN ('fork', 'followup') \
               FROM line JOIN sessions p ON p.id = line.parent_id \
              WHERE line.goes_on AND line.n < 1000) \
         SELECT NOT EXISTS ( \
             SELECT 1 FROM line LEFT JOIN machines m ON m.id = line.machine_uuid \
              WHERE (line.parent_id IS NOT NULL AND NOT line.goes_on) \
                 OR COALESCE(m.kind, '') IN ('dispatch', 'ephemeral') \
                 OR EXISTS (SELECT 1 FROM client_sessions c WHERE c.session_id = line.id) \
                 OR EXISTS (SELECT 1 FROM spawn_tree_grants g WHERE g.child_id = line.id) \
                 OR EXISTS (SELECT 1 FROM session_spawn_capabilities c \
                             WHERE c.capability->>'by_agent' = 'true' \
                               AND (c.session_id = line.id OR c.session_id IN ( \
                                    SELECT l.session_id FROM machine_launches l \
                                     WHERE l.registered_session_id = line.id))) \
                 OR EXISTS (SELECT 1 FROM session_context x \
                             WHERE x.spawn_key = line.id AND x.scope->>'dispatched' = 'true'))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn applies_at_once(pool: &PgPool, owner: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM user_settings WHERE user_id = $1 AND data->$2 = 'true')",
    )
    .bind(owner)
    .bind(SETTING_KEY)
    .fetch_one(pool)
    .await
}

/// The person as this session may act for them: never more than the session.
pub(crate) struct Caller {
    owner: Uuid,
    session_id: String,
    /// The person's rights to schedule and start, without an admin's reach.
    ctx: AuthContext,
    mode: PermissionMode,
    session: crate::inbox::preset::Preset,
    account_id: Option<Uuid>,
    pool_id: Option<Uuid>,
    /// Hook rules every launch has to carry on, beyond those all of them get.
    rules: Vec<HookRule>,
    /// Auto mode rules of the profile the session was started with.
    auto_mode: Option<serde_json::Value>,
    profile_id: Option<Uuid>,
}

impl Caller {
    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
    async fn load<S: SessionsContext>(state: &S, owner: Uuid, session_id: &str) -> ApiResult<Self> {
        let pool = state.pool();
        let gone = || AppError::not_found("calling session not found");
        let person =
            acting_as(pool, owner).await?.ok_or_else(|| AppError::forbidden(OWNER_GONE))?;
        let mut ctx = crate::scheduled_spawns::scheduled_ctx(owner);
        ctx.scopes.retain(|scope| person.has(*scope));
        let session =
            crate::inbox::preset::from_session(pool, owner, session_id).await?.ok_or_else(gone)?;
        let bound: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT ap.account_id, st.pool_id FROM session_tokens st \
               JOIN account_providers ap ON ap.id = st.account_id \
              WHERE st.session_id = $1 ORDER BY st.created_at DESC LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(pool)
        .await?;
        let auto_mode: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT auto_mode FROM session_overrides \
              WHERE session_key = $1 AND auto_mode IS NOT NULL",
        )
        .bind(session_id)
        .fetch_optional(pool)
        .await?;
        let profile_id = match &auto_mode {
            Some(rules) => {
                sqlx::query_scalar(
                    "SELECT id FROM session_profiles WHERE user_id = $1 AND auto_mode = $2 \
                       AND harness = 'claude-code' ORDER BY id LIMIT 1",
                )
                .bind(owner)
                .bind(rules)
                .fetch_optional(pool)
                .await?
            }
            None => None,
        };
        let mut rules = state.hook_policy_for_session(session_id).await?.rules;
        rules.retain(|rule| *rule != no_direct_harness_rule());
        let mode = session.permission_mode.as_deref().and_then(PermissionMode::from_session_label);
        Ok(Self {
            owner,
            session_id: session_id.to_owned(),
            ctx,
            mode: mode.unwrap_or(PermissionMode::Ask),
            session,
            account_id: bound.map(|(account, _)| account),
            pool_id: bound.and_then(|(_, pool)| pool),
            rules,
            auto_mode,
            profile_id,
        })
    }

    /// `req` as the presets take it, once it is within this session's rights.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn checked(&self, pool: &PgPool, req: &LaunchPresetRequest) -> ApiResult<ValidPreset> {
        let valid = crate::routes::presets::writable(&self.ctx, req)?;
        self.within(&valid.target)?;
        let profile = req.template.as_ref().and_then(|t| t.profile_id);
        self.keeps_guards(pool, req.adapter_id.as_deref(), req.account_id, profile).await?;
        Ok(valid)
    }

    /// A target that names no mode runs in whatever its harness or its
    /// dispatcher's profile is set to, so it counts as the most permissive.
    fn within(&self, target: &Target) -> ApiResult<()> {
        let mode = match target {
            Target::Machine { permission_mode, .. } => *permission_mode,
            Target::Container { .. } => None,
        };
        if mode.unwrap_or(PermissionMode::Yolo).within(self.mode) {
            return Ok(());
        }
        let named = mode.map_or("not set, which counts as yolo", store::mode_name);
        Err(AppError::forbidden(format!(
            "the schedule's permission mode is {named}, and this session runs in {}: a schedule \
             never gets more than the session that asks for it. Pass a permission_mode.",
            store::mode_name(self.mode)
        )))
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn keeps_guards(
        &self,
        pool: &PgPool,
        adapter: Option<&str>,
        account: Option<Uuid>,
        profile: Option<Uuid>,
    ) -> ApiResult<()> {
        if !self.rules.is_empty() {
            let kept: Option<Jsonb<Vec<HookRule>>> =
                sqlx::query_scalar("SELECT hooks FROM account_tool_policies WHERE account_id = $1")
                    .bind(account)
                    .fetch_optional(pool)
                    .await?;
            let kept = cctui_proto::hook_policy::normalize_rules(
                kept.map(|rules| rules.0).unwrap_or_default(),
            )
            .unwrap_or_default();
            if !self.rules.iter().all(|rule| kept.contains(rule)) {
                return Err(AppError::forbidden(LOST_GUARDS));
            }
        }
        if let Some(rules) = &self.auto_mode
            && adapter.is_none_or(|a| a == "claude-code")
        {
            let kept: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM session_profiles \
                  WHERE id = $1 AND user_id = $2 AND auto_mode = $3)",
            )
            .bind(profile)
            .bind(self.owner)
            .bind(rules)
            .fetch_one(pool)
            .await?;
            if !kept {
                return Err(AppError::forbidden(LOST_GUARDS));
            }
        }
        Ok(())
    }

    fn harness(&self) -> &str {
        self.session.adapter_id.as_deref().unwrap_or("claude-code")
    }

    /// The harness and model a call asks for; the model is this session's own
    /// where the harness is.
    fn runs(&self, req: &ScheduleToolRequest) -> ApiResult<(String, String)> {
        let adapter = given(req.adapter.as_ref()).unwrap_or_else(|| self.harness().to_owned());
        let own = (adapter == self.harness()).then(|| self.session.model.clone()).flatten();
        let model = given(req.model.as_ref()).or(own).ok_or_else(|| {
            bad(format!("model is required: this session's own is not one {adapter} runs"))
        })?;
        Ok((adapter, model))
    }

    fn folder(&self, req: &ScheduleToolRequest) -> ApiResult<String> {
        given(req.working_dir.as_ref())
            .or_else(|| self.session.working_dir.clone())
            .ok_or_else(|| bad("working_dir is required: an absolute path"))
    }

    /// The person's machine a call names, this session's when it names none.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn machine(&self, pool: &PgPool, name: Option<String>) -> ApiResult<Uuid> {
        let wanted = name.or_else(|| self.session.machine_id.map(|id| id.to_string()));
        let found: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM machines WHERE user_id = $1 AND revoked_at IS NULL \
                AND deleted_at IS NULL AND COALESCE(kind, '') NOT IN ('dispatch', 'ephemeral') \
                AND (id::text = $2 OR name = $2 OR display_name = $2)",
        )
        .bind(self.owner)
        .bind(&wanted)
        .fetch_all(pool)
        .await?;
        let wanted = wanted.unwrap_or_default();
        match found[..] {
            [id] => {
                isolation::refuse_apart(pool, self.session.machine_id, Some(id)).await?;
                Ok(id)
            }
            [] => Err(bad(format!("the person has no machine \"{wanted}\""))),
            _ => Err(bad(format!("several machines are called \"{wanted}\": pass the id"))),
        }
    }
}

/// The caller's prompt, which a person has to be able to read as it is stored.
fn prompt_of(req: &ScheduleToolRequest) -> ApiResult<Option<String>> {
    let Some(prompt) = req.prompt.clone().filter(|p| !p.trim().is_empty()) else {
        return Ok(None);
    };
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(bad(format!(
            "prompt has at most {MAX_PROMPT_CHARS} characters: put the rest in a file and name it"
        )));
    }
    if cctui_crypto::redact::has_user_spans(&prompt) {
        return Err(bad("prompt must not hold <redacted> parts: the person could not check them"));
    }
    Ok(Some(prompt))
}

/// The zone a call names, else the person's: that of their quiet hours, else
/// that of the schedule they changed last.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn zone(pool: &PgPool, owner: Uuid, named: Option<&String>) -> ApiResult<Option<String>> {
    if let Some(name) = given(named) {
        if tz::exists(pool, &name).await? {
            return Ok(Some(name));
        }
        return Err(bad(format!("unknown timezone \"{name}\": use a name such as Asia/Tokyo")));
    }
    Ok(sqlx::query_scalar(
        "SELECT z.name FROM ( \
             SELECT data #>> '{notifications,quiet_hours,tz}' AS name, 1 AS rank, now() AS at \
               FROM user_settings WHERE user_id = $1 \
             UNION ALL SELECT timezone, 2, updated_at FROM presets \
              WHERE user_id = $1 AND timezone <> 'UTC') z \
          WHERE z.name IN (SELECT name FROM pg_timezone_names) \
          ORDER BY z.rank, z.at DESC LIMIT 1",
    )
    .bind(owner)
    .fetch_optional(pool)
    .await?)
}

const NO_ZONE: &str =
    "the person's time zone is not known: pass timezone, a name such as Asia/Tokyo";

#[tracing::instrument(target = "otel", skip_all)]
async fn created<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    req: &ScheduleToolRequest,
) -> ApiResult<LaunchPresetRequest> {
    let pool = state.pool();
    let name = given(req.name.as_ref()).ok_or_else(|| bad("name is required"))?;
    let taken = store::list(pool, Some(caller.owner)).await?;
    if taken.iter().any(|preset| preset.name == name) {
        return Err(AppError::conflict(format!(
            "the person already has a schedule \"{name}\": use update, or another name"
        )));
    }
    let times = given(req.times.as_ref()).ok_or_else(|| bad("times is required"))?;
    let timezone = zone(pool, caller.owner, req.timezone.as_ref()).await?;
    let (adapter, model) = caller.runs(req)?;
    let effort = effort_of(req, &adapter)?;
    let guarded = !caller.rules.is_empty();
    let same_harness = adapter == caller.harness();
    let pooled = caller.pool_id.filter(|_| same_harness && !guarded);
    Ok(LaunchPresetRequest {
        name,
        prompt: prompt_of(req)?.ok_or_else(|| bad("prompt is required"))?,
        machine_id: Some(caller.machine(pool, given(req.machine.as_ref())).await?),
        working_dir: Some(caller.folder(req)?),
        // Of a pool each run may get another account, with other hook rules.
        account_id: caller.account_id.filter(|_| guarded || same_harness && pooled.is_none()),
        pool_id: pooled,
        no_account: caller.session.no_account,
        adapter_id: Some(adapter),
        model: Some(model),
        permission_mode: Some(req.permission_mode.unwrap_or_else(|| calm(caller.mode))),
        cron: Some(times::to_cron(&times).map_err(bad)?),
        timezone: Some(timezone.ok_or_else(|| bad(NO_ZONE))?),
        template: Some(SpawnTemplate {
            effort,
            profile_id: caller.profile_id,
            ..SpawnTemplate::default()
        }),
        ..LaunchPresetRequest::default()
    })
}

fn effort_of(req: &ScheduleToolRequest, adapter: &str) -> ApiResult<Option<String>> {
    given(req.effort.as_ref())
        .map(|effort| SpawnChildRequest::checked_effort(adapter, &effort))
        .transpose()
        .map_err(bad)
}

/// Whip keeps the person's own session going; a scheduled one ends with its work.
const fn calm(mode: PermissionMode) -> PermissionMode {
    if mode.is_whip() { PermissionMode::Yolo } else { mode }
}

/// The write that leaves `preset` as it is: its env and files are kept, a
/// prompt with hidden parts keeps them.
fn request_of(preset: &LaunchPreset) -> LaunchPresetRequest {
    let p = preset.clone();
    LaunchPresetRequest {
        name: p.name,
        prompt: p.prompt,
        machine_id: p.machine_id,
        working_dir: p.working_dir,
        adapter_id: p.adapter_id,
        model: p.model,
        permission_mode: p.permission_mode,
        account_id: p.account_id,
        pool_id: p.pool_id,
        no_account: p.no_account,
        dispatcher_id: p.dispatcher_id,
        profile: p.profile,
        external_sources: p.external_sources,
        fresh_secs: Some(p.fresh_secs),
        on_stale: Some(p.on_stale),
        max_batch: Some(p.max_batch),
        cron: p.cron,
        timezone: Some(p.timezone),
        enabled: Some(p.enabled),
        overlap: Some(p.overlap),
        then_preset_id: p.then_preset_id,
        notify_url: p.notify_url,
        env_keys: Some(p.env_keys),
        env: None,
        template: Some(p.template),
    }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn updated<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    req: &ScheduleToolRequest,
) -> ApiResult<Change> {
    let pool = state.pool();
    let now = named(pool, caller.owner, caller.session.machine_id, req).await?;
    let before = request_of(&now);
    let mut next = before.clone();
    if let Some(name) = given(req.name.as_ref()) {
        next.name = name;
    }
    if let Some(prompt) = prompt_of(req)? {
        next.prompt = prompt;
    }
    if let Some(times) = given(req.times.as_ref()) {
        next.cron = Some(times::to_cron(&times).map_err(bad)?);
    }
    if req.timezone.is_some() {
        next.timezone = zone(pool, caller.owner, req.timezone.as_ref()).await?;
    }
    if let Some(machine) = given(req.machine.as_ref()) {
        next.machine_id = Some(caller.machine(pool, Some(machine)).await?);
    }
    if let Some(adapter) = given(req.adapter.as_ref()) {
        if now.adapter_id.as_ref() != Some(&adapter) && given(req.model.as_ref()).is_none() {
            return Err(bad("model is required with another adapter"));
        }
        next.adapter_id = Some(adapter);
    }
    next.working_dir = given(req.working_dir.as_ref()).or(next.working_dir);
    next.model = given(req.model.as_ref()).or(next.model);
    next.permission_mode = req.permission_mode.or(next.permission_mode);
    let effort = effort_of(req, next.adapter_id.as_deref().unwrap_or("claude-code"))?;
    if let (Some(effort), Some(template)) = (effort, &mut next.template) {
        template.effort = Some(effort);
    }
    let same = serde_json::to_value(&next)? == serde_json::to_value(&before)?;
    if same {
        return Err(bad("nothing would change: pass the fields that should"));
    }
    Ok(Change::Update { id: now.id, seen: now.updated_at, preset: Box::new(next) })
}

/// The person's schedule a call names, by id or name.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn named(
    pool: &PgPool,
    owner: Uuid,
    home: Option<Uuid>,
    req: &ScheduleToolRequest,
) -> ApiResult<LaunchPreset> {
    let wanted = given(req.schedule.as_ref())
        .ok_or_else(|| bad("schedule is required: the name or id of one that list shows"))?;
    let missing = || AppError::not_found(format!("the person has no schedule \"{wanted}\""));
    let found =
        crate::inbox::preset::find(pool, Some(owner), &wanted).await?.ok_or_else(missing)?;
    let preset = store::get(pool, Some(owner), found.id).await?.ok_or_else(missing)?;
    isolation::refuse_apart(pool, home, preset.machine_id).await?;
    Ok(preset)
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn machine_of(pool: &PgPool, session_id: &str) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(session_id)
        .fetch_one(pool)
        .await
}

/// `at` on the clock of `zone`, one per instant.
#[tracing::instrument(target = "otel", skip_all)]
async fn on_the_clock(
    pool: &PgPool,
    at: &[DateTime<Utc>],
    zone: &str,
) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT to_char(t AT TIME ZONE $2, 'Dy YYYY-MM-DD HH24:MI') \
           FROM unnest($1::timestamptz[]) WITH ORDINALITY AS u(t, n) ORDER BY n",
    )
    .bind(at)
    .bind(zone)
    .fetch_all(pool)
    .await
}

/// "Next run: …", in the person's time zone, or why there is none.
#[tracing::instrument(target = "otel", skip_all)]
async fn next_run(pool: &PgPool, preset: &LaunchPreset, zone: Option<&str>) -> ApiResult<String> {
    let Some(at) = preset.next_fire_at else {
        let why = if preset.cron.is_none() { "it has no times" } else { "it is paused" };
        return Ok(format!("No next run: {why}."));
    };
    let zone = zone.unwrap_or(&preset.timezone);
    let at = on_the_clock(pool, &[at], zone).await?.concat();
    Ok(format!("Next run: {at} ({zone})."))
}

type LastRun = (Option<Uuid>, DateTime<Utc>, Option<String>, Option<String>, Option<String>);

#[tracing::instrument(target = "otel", skip_all)]
async fn lines(pool: &PgPool, presets: &[LaunchPreset], results: bool) -> ApiResult<Vec<String>> {
    let ids: Vec<Uuid> = presets.iter().map(|p| p.id).collect();
    let runs: Vec<LastRun> = sqlx::query_as(
        "SELECT DISTINCT ON (r.preset_id) r.preset_id, r.created_at, s.status, o.status, \
                o.headline \
           FROM session_runs r LEFT JOIN sessions s ON s.id = r.session_id \
           LEFT JOIN LATERAL (SELECT status, headline FROM session_outcomes \
                               WHERE session_id = r.session_id \
                               ORDER BY created_at DESC LIMIT 1) o ON true \
          WHERE r.preset_id = ANY($1) AND r.spawn_key NOT LIKE 'child:%' \
          ORDER BY r.preset_id, r.created_at DESC",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let Some(owner) = presets.first().map(|p| p.user_id) else { return Ok(Vec::new()) };
    let zone = zone(pool, owner, None).await?;
    let mut out = Vec::with_capacity(presets.len());
    for preset in presets {
        let state = if preset.enabled { "on" } else { "paused" };
        let when = times::in_words(preset.cron.as_deref(), &preset.timezone);
        let next = next_run(pool, preset, zone.as_deref()).await?;
        let last = match runs.iter().find(|(id, ..)| *id == Some(preset.id)) {
            None => "Last run: none.".to_owned(),
            Some((_, at, session, outcome, headline)) => {
                let zone = zone.as_deref().unwrap_or(&preset.timezone);
                let at = on_the_clock(pool, &[*at], zone).await?.concat();
                let how = outcome.as_deref().or(session.as_deref()).unwrap_or("starting");
                let said = headline.as_deref().filter(|_| results);
                said.map_or_else(
                    || format!("Last run: {at}, {how}."),
                    |said| format!("Last run: {at}, {how}: {said}."),
                )
            }
        };
        out.push(format!("{} ({state}, id {}): {when}. {next} {last}", preset.name, preset.id));
    }
    Ok(out)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn list(pool: &PgPool, owner: Uuid, home: Option<Uuid>, results: bool) -> ApiResult<String> {
    let mut presets = Vec::new();
    for preset in store::list(pool, Some(owner)).await? {
        if !isolation::machines_apart(pool, home, preset.machine_id).await? {
            presets.push(preset);
        }
    }
    if presets.is_empty() {
        return Ok("The person has no schedules.".to_owned());
    }
    Ok(lines(pool, &presets, results).await?.join("\n"))
}

#[tracing::instrument(target = "otel", skip_all)]
async fn show(pool: &PgPool, preset: &LaunchPreset, all: bool) -> ApiResult<String> {
    let mut out = lines(pool, std::slice::from_ref(preset), all).await?;
    out.extend(
        proposals::facts(pool, &request_of(preset))
            .await?
            .into_iter()
            .filter(|(label, _)| all || !proposals::PRIVATE.contains(label))
            .map(|(label, value)| format!("{label}: {value}")),
    );
    if all {
        let prompt = cctui_crypto::redact::mask_user_spans(&preset.prompt);
        out.push(format!("Prompt:\n{prompt}"));
    }
    Ok(out.join("\n"))
}

/// A slot and a slice of the budget, held as for a child of `caller`. `key` is
/// the inbox event that will start the session.
#[tracing::instrument(target = "otel", skip_all)]
async fn reserve<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    key: Uuid,
    req: &SpawnChildRequest,
) -> ApiResult<cctui_proto::api::SpawnCapability> {
    state.reserve_start(caller.owner, &caller.session_id, req, key).await
}

/// The event is there and carries the limits. Under its key they would hold
/// the slot of a child that never registers.
#[tracing::instrument(target = "otel", skip_all)]
async fn handed_over(pool: &PgPool, key: Uuid) {
    if let Err(e) = spawn_capabilities::delete(pool, &key.to_string()).await {
        tracing::error!(%key, error = %e, "a start keeps a slot for good");
    }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn give_back(pool: &PgPool, key: Uuid) {
    handed_over(pool, key).await;
    let done = sqlx::query("DELETE FROM spawn_tree_grants WHERE child_id = $1")
        .bind(key.to_string())
        .execute(pool)
        .await;
    if let Err(e) = done {
        tracing::error!(%key, error = %e, "a slot held for a start was not given back");
    }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn run_now<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    req: &ScheduleToolRequest,
) -> ApiResult<String> {
    let preset = named(state.pool(), caller.owner, caller.session.machine_id, req).await?;
    let valid = caller.checked(state.pool(), &request_of(&preset)).await?;
    let start = SpawnChildRequest {
        // A dispatcher's profile picks its harness: only the other limits apply.
        adapter: preset.adapter_id.clone().unwrap_or_else(|| "claude-code".to_owned()),
        prompt: valid.prompt,
        permission_mode: preset.permission_mode,
        ..SpawnChildRequest::default()
    };
    let key = Uuid::new_v4();
    let limits = reserve(state, caller, key, &start).await?;
    let start = crate::inbox::schedule::Start { event: key, limits };
    let ran =
        crate::routes::presets::run_started(state, &caller.ctx, preset.id, None, Some(&start));
    if let Err(e) = ran.await {
        give_back(state.pool(), key).await;
        return Err(e);
    }
    handed_over(state.pool(), key).await;
    let zone = zone(state.pool(), caller.owner, None).await?;
    Ok(format!(
        "\"{}\" runs now, as a session of the person's own: its answer does not come back to \
         you. {}",
        preset.name,
        next_run(state.pool(), &preset, zone.as_deref()).await?
    ))
}

#[tracing::instrument(target = "otel", skip_all)]
async fn start_time(
    pool: &PgPool,
    req: &ScheduleToolRequest,
    zone: Option<&str>,
) -> ApiResult<DateTime<Utc>> {
    let raw = given(req.at.as_ref()).ok_or_else(|| bad("at is required: when to start"))?;
    let now = Utc::now();
    let today: NaiveDateTime = sqlx::query_scalar("SELECT $1::timestamptz AT TIME ZONE $2")
        .bind(now)
        .bind(zone.unwrap_or(tz::UTC))
        .fetch_one(pool)
        .await?;
    let at = match times::once(&raw, now, today.date()).map_err(bad)? {
        times::Once::At(at) => at,
        times::Once::Local(wall) => {
            sqlx::query_scalar("SELECT $1::timestamp AT TIME ZONE $2")
                .bind(wall)
                .bind(zone.ok_or_else(|| bad(NO_ZONE))?)
                .fetch_one(pool)
                .await?
        }
    };
    crate::scheduled_messages::parse_deliver_at(&at.to_rfc3339(), now)
        .map_err(|e| bad(e.to_string().replace("deliver_at", "at")))
}

#[tracing::instrument(target = "otel", skip_all)]
async fn once<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    req: &ScheduleToolRequest,
) -> ApiResult<String> {
    let pool = state.pool();
    if !state.config().features.contains(Feature::Scheduling) {
        return Err(AppError::conflict("starts at a given time are switched off on this server"));
    }
    caller.ctx.requires(Scope::Spawn).map_err(|code| {
        AppError::new(code, "the person may not start sessions, so neither may this one")
    })?;
    let zone = zone(pool, caller.owner, req.timezone.as_ref()).await?;
    let at = start_time(pool, req, zone.as_deref()).await?;
    let prompt = prompt_of(req)?.ok_or_else(|| bad("prompt is required"))?;
    let machine = caller.machine(pool, given(req.machine.as_ref())).await?;
    let folder = caller.folder(req)?;
    if !folder.starts_with(['/', '~']) {
        return Err(bad("working_dir must be an absolute path"));
    }
    let (adapter, model) = caller.runs(req)?;
    let guarded = !caller.rules.is_empty();
    let same_harness = adapter == caller.harness();
    let account = caller.account_id.filter(|_| guarded || same_harness);
    caller.keeps_guards(pool, Some(&adapter), account, caller.profile_id).await?;
    let account_name: Option<String> =
        sqlx::query_scalar("SELECT name FROM accounts WHERE id = $1")
            .bind(account)
            .fetch_optional(pool)
            .await?;
    let in_pool = caller.session.pool_name.clone().filter(|_| same_harness && !guarded);
    let effort = effort_of(req, &adapter)?;
    let start = SpawnChildRequest {
        adapter,
        model: Some(model),
        effort,
        prompt,
        permission_mode: Some(req.permission_mode.unwrap_or_else(|| calm(caller.mode))),
        name: given(req.name.as_ref()),
        ..SpawnChildRequest::default()
    };
    let key = Uuid::new_v4();
    let mut limits = reserve(state, caller, key, &start).await?;
    limits.by_agent = true;
    let account = account_name.filter(|_| in_pool.is_none());
    let auto = account.is_none() && in_pool.is_none() && !caller.session.no_account;
    let spawn: SpawnRequest = serde_json::from_value(serde_json::json!({
        "machine_id": machine.to_string(),
        "working_dir": folder,
        "prompt": start.prompt,
        "name": start.name,
        "adapter_id": start.adapter,
        "permission_mode": start.permission_mode,
        "model": start.model,
        "effort": start.effort,
        "account": account,
        "pool": in_pool,
        "no_account": caller.session.no_account,
        "auto_account": auto,
        "profile_id": caller.profile_id,
        "spawn_capability": limits,
    }))?;
    if let Err(e) = schedule_start(state, caller, &spawn, at, key).await {
        give_back(pool, key).await;
        return Err(e);
    }
    handed_over(pool, key).await;
    let zone = zone.unwrap_or_else(|| tz::UTC.to_owned());
    let at = on_the_clock(pool, &[at], &zone).await?.concat();
    Ok(format!(
        "One session starts {at} ({zone}), as the person's own: its answer does not come back to \
         you. Until then it stands among their drafts, where they can change or stop it."
    ))
}

#[tracing::instrument(target = "otel", skip_all)]
async fn schedule_start<S: SessionsContext>(
    state: &S,
    caller: &Caller,
    spawn: &SpawnRequest,
    at: DateTime<Utc>,
    event: Uuid,
) -> ApiResult<()> {
    let (_, Json(draft)) = crate::routes::spawn::save_draft(state, &caller.ctx, spawn, &[]).await?;
    let draft = draft.command_id.to_string();
    let queued = crate::scheduled_spawns::schedule_as(
        state.pool(),
        state.bus(),
        &draft,
        Some(caller.owner),
        at,
        event,
    )
    .await;
    if let Err(e) = queued {
        sqlx::query("DELETE FROM sessions WHERE id = $1 AND status = 'draft'")
            .bind(&draft)
            .execute(state.pool())
            .await?;
        return Err(e.into());
    }
    Ok(())
}
