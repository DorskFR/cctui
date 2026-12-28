use axum::Json;
use cctui_proto::api::presets::OnStale;
use cctui_proto::api::{DispatchRequest, SpawnRequest};
use cctui_server_kernel::store::chosen_mode;
use sqlx::PgPool;
use uuid::Uuid;

use super::claim::{BatchEvent, ClaimedLane};
use super::deliver::Outcome;
use crate::context::SessionsContext;
use crate::followup::FollowupPrompt;

pub const REGISTER_WAIT_SECS: i64 = 300;
pub const PRESET_GONE: &str = "the lane's preset no longer exists";
pub const MACHINE_GONE: &str = "the preset's machine no longer exists or was revoked";
pub const DISPATCHER_GONE: &str = "the preset's dispatcher no longer exists or was revoked";
pub const UNDELIVERED: &str = "an earlier attempt of this batch never reached the daemon";
pub const WRITER_GONE: &str =
    "the key that saved this preset no longer exists; save the preset again to run it";
pub const NO_SPAWN: &str = "this preset's scopes do not include spawn";
pub const RESAVED: &str = "the preset was saved again while its run started";
/// In a run's payload: the limits of the session that asked for it.
pub const LIMITS: &str = "limits";
const RELOADS: u8 = 3;

pub type RunAs = Result<crate::auth::AuthContext, &'static str>;
const LABELLED_SOURCES: &[&str] = &["schedule", "webhook"];
const RUN_LABEL_COLOR: &str = "210";
const MAX_BATCH_FILE_BYTES: usize = 1024 * 1024;
const NOT_REUSABLE: &[&str] = &["ended", "archived", "failed", "queued", "draft"];

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Preset {
    pub id: Option<Uuid>,
    pub user_id: Uuid,
    pub name: String,
    pub prompt: String,
    pub machine_id: Option<Uuid>,
    pub working_dir: Option<String>,
    pub adapter_id: Option<String>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    pub account_name: Option<String>,
    pub pool_name: Option<String>,
    pub no_account: bool,
    pub profile: Option<String>,
    pub fresh_secs: i32,
    pub on_stale: String,
    pub notify_url: Option<String>,
    pub machine_live: bool,
    pub dispatcher_name: Option<String>,
    pub sealed_env: Option<String>,
    pub sealed_prompt: Option<String>,
    pub template: sqlx::types::Json<cctui_proto::api::presets::SpawnTemplate>,
    pub writer_key_id: Option<Uuid>,
    pub writer_scopes: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Current {
    pub id: String,
    pub status: String,
    pub adapter_id: Option<String>,
    pub model: Option<String>,
    pub idle_secs: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Reply(String),
    Followup { parent: String },
    Spawn,
}

impl Plan {
    #[must_use]
    pub const fn delivered_as(&self) -> &'static str {
        match self {
            Self::Reply(_) => "reply",
            Self::Followup { .. } => "followup",
            Self::Spawn => "spawn",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prior {
    None,
    Launched(String),
    Awaiting,
    Undelivered,
    Refused(String),
}

#[must_use]
pub fn reuse_window_secs(fresh_secs: i32, current: &Current) -> i64 {
    let cache = crate::keepalive::default_interval_secs(
        current.adapter_id.as_deref(),
        current.model.as_deref(),
    );
    i64::from(fresh_secs).min(i64::from(cache))
}

#[must_use]
pub fn plan(
    fresh_secs: i32,
    on_stale: OnStale,
    current: Option<&Current>,
    parent_override: Option<&str>,
) -> Plan {
    if let Some(s) = current
        && !NOT_REUSABLE.contains(&s.status.as_str())
        && s.idle_secs < reuse_window_secs(fresh_secs, s)
    {
        return Plan::Reply(s.id.clone());
    }
    // A wake goes on from the session that set it, whatever the preset does with
    // its next run.
    let parent = parent_override.or_else(|| match on_stale {
        OnStale::Followup => current.map(|s| s.id.as_str()),
        OnStale::New => None,
    });
    parent.map_or(Plan::Spawn, |parent| Plan::Followup { parent: parent.to_owned() })
}

/// A reply carries text only, so a batch with files starts a session instead.
#[must_use]
pub fn with_files(plan: Plan, on_stale: OnStale, has_files: bool) -> Plan {
    match (plan, on_stale) {
        (Plan::Reply(parent), OnStale::Followup) if has_files => Plan::Followup { parent },
        (Plan::Reply(_), OnStale::New) if has_files => Plan::Spawn,
        (plan, _) => plan,
    }
}

#[must_use]
pub fn prior_from(state: &str, detail: Option<String>, session_id: String, alive: bool) -> Prior {
    if state == "delivery_failed"
        && detail.as_deref() == Some(cctui_server_kernel::dispatch_types::LAUNCH_NEVER_ANSWERED)
    {
        return Prior::Awaiting;
    }
    if alive {
        return Prior::Launched(session_id);
    }
    match state {
        "refused" => Prior::Refused(detail.unwrap_or_else(|| "no detail".to_owned())),
        "delivery_failed" => Prior::Undelivered,
        "prepared" => Prior::Awaiting,
        _ => Prior::Launched(session_id),
    }
}

pub async fn prior_launch(pool: &PgPool, batch_id: Uuid) -> sqlx::Result<Prior> {
    let row: Option<(String, Option<String>, String, bool)> = sqlx::query_as(
        "SELECT ml.state, ml.detail, COALESCE(ml.registered_session_id, ml.session_id), \
                EXISTS (SELECT 1 FROM sessions s \
                        WHERE s.id = COALESCE(ml.registered_session_id, ml.session_id) \
                          AND s.status <> 'failed' AND s.end_reason IS DISTINCT FROM 'spawn_failed') \
         FROM machine_launches ml WHERE ml.command_id = $1",
    )
    .bind(batch_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map_or(Prior::None, |(state, detail, session, alive)| {
        prior_from(&state, detail, session, alive)
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct Found {
    pub id: Uuid,
    pub user_id: Uuid,
    pub external_sources: bool,
}

/// `owner` is [`crate::auth::AuthContext::owner_filter`]; an id beats a name.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn find(pool: &PgPool, owner: Option<Uuid>, preset: &str) -> sqlx::Result<Option<Found>> {
    sqlx::query_as(
        "SELECT id, user_id, external_sources FROM presets \
         WHERE (id::text = $1 OR name = $1) AND ($2::uuid IS NULL OR user_id = $2) \
         ORDER BY id::text = $1 DESC, created_at LIMIT 1",
    )
    .bind(preset)
    .bind(owner)
    .fetch_optional(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn lane(
    pool: &PgPool,
    user_id: Uuid,
    preset_id: Uuid,
    topic: &str,
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO inbox_lanes (user_id, key, preset_id) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, key) DO UPDATE SET preset_id = EXCLUDED.preset_id \
         RETURNING id",
    )
    .bind(user_id)
    .bind(super::preset_lane_key(preset_id, topic))
    .bind(preset_id)
    .fetch_one(pool)
    .await
}

#[derive(sqlx::FromRow)]
struct SessionPreset {
    #[sqlx(flatten)]
    preset: Preset,
    launched_model: Option<String>,
    chosen_mode: Option<String>,
}

const FROM_SESSION_SQL: &str = concat!(
    "SELECT NULL::uuid AS id, $2::uuid AS user_id, \
                COALESCE(s.session_name, '') AS name, '' AS prompt, \
                s.machine_uuid AS machine_id, s.working_dir, s.adapter_id, s.model, \
                s.permission_mode, \
                (SELECT a.name FROM session_tokens st \
                 JOIN account_providers ap ON ap.id = st.account_id \
                 JOIN accounts a ON a.id = ap.account_id \
                 WHERE st.session_id = s.id ORDER BY st.created_at DESC LIMIT 1) AS account_name, \
                (SELECT po.name FROM session_tokens st \
                 JOIN account_providers ap ON ap.id = st.account_id \
                 LEFT JOIN account_pools po ON po.id = st.pool_id AND po.user_id = $2 \
                 WHERE st.session_id = s.id ORDER BY st.created_at DESC LIMIT 1) AS pool_name, \
                EXISTS (SELECT 1 FROM session_overrides o \
                        WHERE o.session_key = s.id AND o.own_login) \
                AND NOT EXISTS (SELECT 1 FROM session_tokens st \
                                WHERE st.session_id = s.id) AS no_account, \
                NULL::text AS profile, 0 AS fresh_secs, \
                'followup' AS on_stale, NULL::text AS notify_url, \
                m.id IS NOT NULL AS machine_live, NULL::text AS dispatcher_name, \
                NULL::text AS sealed_env, NULL::text AS sealed_prompt, '{}'::jsonb AS template, \
                NULL::uuid AS writer_key_id, NULL::text[] AS writer_scopes, ",
    crate::followup::launched_model_sql!(),
    " AS launched_model, ",
    cctui_server_kernel::chosen_mode_sql!("s"),
    " AS chosen_mode \
     FROM sessions s \
     LEFT JOIN machines m ON m.id = s.machine_uuid \
          AND m.revoked_at IS NULL AND m.deleted_at IS NULL \
     WHERE s.id = $1"
);

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner, session_id = %session_id))]
pub async fn from_session(
    pool: &PgPool,
    owner: Uuid,
    session_id: &str,
) -> sqlx::Result<Option<Preset>> {
    let found: Option<SessionPreset> =
        sqlx::query_as(FROM_SESSION_SQL).bind(session_id).bind(owner).fetch_optional(pool).await?;
    Ok(found.map(|SessionPreset { preset: mut target, launched_model, chosen_mode }| {
        target.model = cctui_proto::api::auto_followup::followup_model(
            target.model.as_deref(),
            launched_model.as_deref(),
        );
        target.permission_mode = cctui_proto::adapter::PermissionMode::to_give(
            chosen_mode.as_deref(),
            target.permission_mode.as_deref(),
        )
        .map(|mode| chosen_mode::label(mode).to_owned());
        // Bound to one member, it could not switch once that is used up.
        if target.pool_name.is_some() {
            target.account_name = None;
        }
        target
    }))
}

/// A session lane whose session is gone follows up from the parent its events
/// name; `None` when they name none, or it no longer exists.
pub async fn follow_up_orphan<S: SessionsContext>(
    state: &S,
    lane: &ClaimedLane,
    events: &[BatchEvent],
) -> sqlx::Result<Option<Outcome>> {
    let Some(event) = events.first() else { return Ok(None) };
    if let Some(outcome) =
        reconcile_launch(state.pool(), lane.id, event.batch_id, "followup").await?
    {
        return Ok(Some(outcome));
    }
    let Some(parent) = parent_override(events) else { return Ok(None) };
    let Some(target) = from_session(state.pool(), lane.user_id, parent).await? else {
        return Ok(None);
    };
    let plan = Plan::Followup { parent: parent.to_owned() };
    let ctx = run_as(state.pool(), &target).await?;
    spawn(state, lane, &target, ctx, &plan, events, Vec::new()).await.map(Some)
}

/// The owner a run of `preset` acts as, within the scopes it was saved with.
///
/// A preset saved before those were recorded takes them from its recorded
/// writer's grant, and is refused once that key is gone; one with no recorded
/// writer runs within the owner's ceiling. [`RESAVED`]: `preset` is stale, load it again.
pub async fn run_as(pool: &PgPool, preset: &Preset) -> sqlx::Result<RunAs> {
    let Some(mut ctx) = super::queued::acting_as(pool, preset.user_id).await? else {
        return Ok(Err(super::queued::OWNER_GONE));
    };
    let saved = match (&preset.writer_scopes, preset.writer_key_id, preset.id) {
        (Some(saved), ..) => Some(saved.clone()),
        (None, Some(writer), Some(id)) => match backfill(pool, id, preset.user_id, writer).await? {
            Ok(saved) => Some(saved),
            Err(reason) => return Ok(Err(reason)),
        },
        _ => None,
    };
    if let Some(saved) = saved {
        ctx.scopes.retain(|scope| saved.iter().any(|s| s == scope.as_str()));
    }
    Ok(Ok(ctx))
}

async fn backfill(
    pool: &PgPool,
    preset_id: Uuid,
    owner: Uuid,
    writer: Uuid,
) -> sqlx::Result<Result<Vec<String>, &'static str>> {
    let Some(granted) = crate::auth::granted_scopes(pool, owner, writer).await? else {
        return Ok(Err(WRITER_GONE));
    };
    let mut granted: Vec<String> = granted.iter().map(|s| s.as_str().to_owned()).collect();
    granted.sort_unstable();
    let stored = sqlx::query(
        "UPDATE presets SET writer_scopes = $2 \
         WHERE id = $1 AND writer_key_id = $3 AND writer_scopes IS NULL",
    )
    .bind(preset_id)
    .bind(&granted)
    .bind(writer)
    .execute(pool)
    .await?;
    Ok(if stored.rows_affected() == 1 { Ok(granted) } else { Err(RESAVED) })
}

/// `preset_id` with the context its run acts as, loaded together.
pub async fn load_run(pool: &PgPool, preset_id: Uuid) -> sqlx::Result<Option<(Preset, RunAs)>> {
    let mut attempt = 0;
    loop {
        let Some(preset) = load(pool, preset_id).await? else { return Ok(None) };
        let ctx = run_as(pool, &preset).await?;
        attempt += 1;
        if !matches!(ctx, Err(RESAVED)) || attempt == RELOADS {
            return Ok(Some((preset, ctx)));
        }
    }
}

pub async fn load(pool: &PgPool, preset_id: Uuid) -> sqlx::Result<Option<Preset>> {
    sqlx::query_as(
        "SELECT p.id, p.user_id, p.name, p.prompt, p.machine_id, p.working_dir, \
                p.adapter_id, \
                p.model, p.permission_mode, a.name AS account_name, ap.name AS pool_name, \
                p.no_account, p.profile, p.fresh_secs, p.on_stale, p.notify_url, \
                m.id IS NOT NULL AS machine_live, d.name AS dispatcher_name, p.sealed_env, \
                p.sealed_prompt, p.template, p.writer_key_id, p.writer_scopes \
         FROM presets p \
         LEFT JOIN accounts a ON a.id = p.account_id \
         LEFT JOIN account_pools ap ON ap.id = p.pool_id \
         LEFT JOIN machines m ON m.id = p.machine_id AND m.user_id = p.user_id \
              AND m.revoked_at IS NULL AND m.deleted_at IS NULL \
         LEFT JOIN dispatchers d ON d.id = p.dispatcher_id AND d.user_id = p.user_id \
              AND d.revoked_at IS NULL AND d.deleted_at IS NULL \
         WHERE p.id = $1",
    )
    .bind(preset_id)
    .fetch_optional(pool)
    .await
}

async fn current(pool: &PgPool, session_id: &str) -> sqlx::Result<Option<Current>> {
    sqlx::query_as(
        "SELECT id, status, adapter_id, model, \
                EXTRACT(EPOCH FROM now() - last_heartbeat)::bigint AS idle_secs \
         FROM sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
}

/// A preset may have a reusable session on a different machine from the one
/// configured for new runs. Consult the same reuse policy before reserving
/// text-only batches. A batch that carries files needs the launch machine.
pub(super) async fn split_targets(
    pool: &PgPool,
    lane: Option<Uuid>,
) -> sqlx::Result<(Vec<Uuid>, Vec<Uuid>)> {
    #[derive(sqlx::FromRow)]
    struct SplitTarget {
        lane: Uuid,
        fresh_secs: i32,
        has_files: bool,
        #[sqlx(flatten)]
        current: Current,
    }
    let split: Vec<SplitTarget> = sqlx::query_as(
        "SELECT l.id AS lane, p.fresh_secs, s.id, s.status, s.adapter_id, s.model, \
                EXTRACT(EPOCH FROM now() - s.last_heartbeat)::bigint AS idle_secs, \
                EXISTS (SELECT 1 FROM inbox_events e WHERE e.lane_id=l.id AND e.status='pending' \
                   AND e.not_before<=now() AND e.source='webhook' AND e.payload ? 'raw') AS has_files \
         FROM inbox_lanes l JOIN presets p ON p.id=l.preset_id JOIN sessions s ON s.id=l.session_id \
         WHERE ($1::uuid IS NULL OR l.id=$1) AND p.machine_id IS NOT NULL AND s.machine_uuid IS NOT NULL \
           AND s.machine_uuid<>p.machine_id AND EXISTS (SELECT 1 FROM inbox_events e \
             WHERE e.lane_id=l.id AND e.status='pending' AND e.not_before<=now())",
    )
    .bind(lane)
    .fetch_all(pool)
    .await?;
    let (mut reply, mut spawn) = (Vec::new(), Vec::new());
    for target in split {
        let planned = plan(target.fresh_secs, OnStale::Followup, Some(&target.current), None);
        if !target.has_files && matches!(planned, Plan::Reply(_)) {
            reply.push(target.lane);
        } else {
            spawn.push(target.lane);
        }
    }
    Ok((reply, spawn))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Session(Option<Current>),
    /// A just-registered spawn may be mid-turn: only the claim filter knows.
    Wait,
}

pub async fn resolve(pool: &PgPool, lane: &ClaimedLane) -> sqlx::Result<Resolved> {
    if let Some(session_id) = lane.session_id.as_deref() {
        return Ok(Resolved::Session(current(pool, session_id).await?));
    }
    let Some(command) = lane.spawn_command_id else { return Ok(Resolved::Session(None)) };
    let launch: Option<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT ml.state, s.id, ml.created_at > now() - $2::bigint * interval '1 second' \
         FROM machine_launches ml \
         LEFT JOIN sessions s ON s.id = COALESCE(ml.registered_session_id, ml.session_id) \
         WHERE ml.command_id = $1",
    )
    .bind(command)
    .bind(REGISTER_WAIT_SECS)
    .fetch_optional(pool)
    .await?;
    match launch {
        Some((_, Some(session_id), _)) => {
            sqlx::query(
                "UPDATE inbox_lanes SET session_id = $2, spawn_command_id = NULL \
                 WHERE id = $1 AND spawn_command_id = $3",
            )
            .bind(lane.id)
            .bind(&session_id)
            .bind(command)
            .execute(pool)
            .await?;
            Ok(Resolved::Wait)
        }
        Some((state, None, true)) if !matches!(state.as_str(), "refused" | "delivery_failed") => {
            Ok(Resolved::Wait)
        }
        _ => {
            set_spawn(pool, lane.id, None).await?;
            Ok(Resolved::Session(None))
        }
    }
}

async fn set_spawn(pool: &PgPool, lane_id: Uuid, command: Option<Uuid>) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE inbox_lanes SET spawn_command_id = $2, \
             session_id = CASE WHEN $2::uuid IS NULL THEN session_id END \
         WHERE id = $1",
    )
    .bind(lane_id)
    .bind(command)
    .execute(pool)
    .await
    .map(|_| ())
}

/// The newest event naming a parent wins: an approval answers its asker.
fn parent_override(events: &[BatchEvent]) -> Option<&str> {
    events.iter().rev().find_map(|e| e.parent_session_id.as_deref())
}

/// What the run is asked to do. A batch of nothing but wakes comes without the
/// preset's prompt: the session that set them is at that work already.
fn ask_of(preset: &Preset, events: &[BatchEvent], text: String) -> String {
    if events.iter().all(|e| e.parent_session_id.is_some()) {
        text
    } else {
        instruction(preset, &text)
    }
}

#[must_use]
pub fn instruction(preset: &Preset, text: &str) -> String {
    match preset.prompt.trim_end() {
        "" => text.to_owned(),
        prompt => format!("{prompt}\n\n{text}"),
    }
}

#[must_use]
pub fn spawn_request(preset: &Preset, plan: &Plan, prompt: &str) -> Option<SpawnRequest> {
    let parent = match plan {
        Plan::Followup { parent } => Some(parent.as_str()),
        Plan::Spawn | Plan::Reply(_) => None,
    };
    let template = &preset.template.0;
    serde_json::from_value(serde_json::json!({
        "machine_id": preset.machine_id?.to_string(),
        "working_dir": preset.working_dir.as_deref()?,
        "adapter_id": preset.adapter_id,
        "model": preset.model,
        "permission_mode": preset.permission_mode,
        "account": preset.account_name,
        "pool": preset.pool_name,
        "no_account": preset.no_account,
        "auto_account": preset.account_name.is_none() && preset.pool_name.is_none(),
        "name": preset.name,
        "prompt": prompt,
        "relation": parent.map(|_| crate::followup::RELATION),
        "parent_session_id": parent,
        "effort": template.effort,
        "service_tier": template.service_tier,
        "label_ids": template.label_ids,
        "context": template.context,
        "profile_id": template.profile_id,
        "auto_archive": template.auto_archive,
    }))
    .ok()
}

/// The preset with its real prompt: a stored one has its `<redacted>` spans masked.
pub fn opened(mut preset: Preset, key: impl FnOnce() -> Vec<u8>) -> Result<Preset, &'static str> {
    const UNSEALABLE: &str = "the preset's sealed prompt does not decrypt with the vault key";
    let Some(sealed) = preset.sealed_prompt.take() else { return Ok(preset) };
    let key = key();
    if key.is_empty() {
        return Err(UNSEALABLE);
    }
    preset.prompt = crate::crypto::decrypt(&sealed, &key).ok_or(UNSEALABLE)?;
    Ok(preset)
}

type Files = (Vec<cctui_proto::adapter::BootstrapFile>, Vec<crate::uploads::RawUpload>);

/// The files stored with the preset, ahead of the batch's own.
async fn template_files<S: SessionsContext>(state: &S, preset: &Preset) -> Result<Files, String> {
    let Some(id) = preset.id else { return Ok((Vec::new(), Vec::new())) };
    let key = crate::presets::store::files_key(id);
    crate::routes::spawn::load_draft_uploads::<S>(state.pool(), &key, &[])
        .await
        .map_err(|e| e.into_parts().1.0.error)
}

/// The preset's sealed env, opened for one run.
pub fn run_env(
    preset: &Preset,
    key: impl FnOnce() -> Vec<u8>,
) -> Result<crate::sealed_env::EnvMap, &'static str> {
    crate::sealed_env::unseal(preset.sealed_env.as_deref(), key)
        .map_err(crate::sealed_env::SealError::message)
}

/// Account credentials are minted by the dispatch itself.
#[must_use]
pub fn dispatch_request(
    preset: &Preset,
    dispatcher: String,
    batch_id: Uuid,
    prompt: &str,
    env: &crate::sealed_env::EnvMap,
) -> DispatchRequest {
    let mut payload = serde_json::json!({
        "profile": preset.profile,
        "prompt": prompt,
        "name": preset.name,
    });
    if !env.is_empty() {
        payload["env"] = serde_json::json!(env);
    }
    DispatchRequest {
        dispatcher,
        session_id: Some(batch_id.to_string()),
        timeout: None,
        reply_url: None,
        notify_url: preset.notify_url.clone(),
        notify_secret: None,
        payload,
        account: None,
        provider: None,
        accounts: Vec::new(),
        label_ids: Vec::new(),
    }
}

/// `ask` behind the children the follow-up takes over. It does so only from an
/// archived session.
async fn told_children(pool: &PgPool, plan: &Plan, ask: &str) -> sqlx::Result<String> {
    let Plan::Followup { parent } = plan else { return Ok(ask.to_owned()) };
    let archived: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND status = 'archived')",
    )
    .bind(parent)
    .fetch_one(pool)
    .await?;
    Ok(if archived {
        crate::handover::brief::in_front(pool, parent, ask).await
    } else {
        ask.to_owned()
    })
}

/// What a follow-up a session caused itself takes over from it.
///
/// Always its limits, or a timer would be the way out of them, and without a
/// preset its effort and labels. A run its preset starts has the preset's
/// settings.
async fn take_over(
    pool: &PgPool,
    preset: &Preset,
    plan: &Plan,
    events: &[BatchEvent],
    req: &mut SpawnRequest,
) -> sqlx::Result<()> {
    let Plan::Followup { parent } = plan else { return Ok(()) };
    if parent_override(events) != Some(parent.as_str()) {
        return Ok(());
    }
    req.spawn_capability = crate::followup_op::limits_of(pool, parent).await?;
    if preset.id.is_none() {
        let own_wake = events.iter().all(|e| e.source == super::Source::Timer.as_str());
        crate::followup_op::carry_settings(pool, parent, req, own_wake).await?;
    }
    Ok(())
}

/// What the run of a session may spend and start, when one asked for it. A
/// payload may come from outside, the reservation of its event cannot.
#[tracing::instrument(target = "otel", skip_all)]
async fn limits_of_starter(
    pool: &PgPool,
    batch_id: Uuid,
) -> sqlx::Result<Option<cctui_proto::api::SpawnCapability>> {
    let limits: Option<sqlx::types::Json<_>> = sqlx::query_scalar(
        "SELECT e.payload->$2 FROM inbox_events e \
           JOIN spawn_tree_grants g ON g.child_id = e.id::text \
          WHERE e.batch_id = $1 AND e.payload ? $2 ORDER BY e.seq LIMIT 1",
    )
    .bind(batch_id)
    .bind(LIMITS)
    .fetch_optional(pool)
    .await?;
    Ok(limits.map(|limits| limits.0))
}

/// A parent that no longer exists degrades to a plain spawn prompt.
pub async fn spawn_prompt(
    pool: &PgPool,
    plan: &Plan,
    instruction: String,
) -> sqlx::Result<FollowupPrompt> {
    let without_brief = |prompt| FollowupPrompt { prompt, file: None };
    let Plan::Followup { parent } = plan else { return Ok(without_brief(instruction)) };
    let rendered = crate::followup::render_followup_prompt(pool, parent, &instruction).await?;
    Ok(rendered.unwrap_or_else(|| without_brief(instruction)))
}

#[must_use]
pub fn brief_upload(
    file: String,
) -> (cctui_proto::adapter::BootstrapFile, crate::uploads::RawUpload) {
    use base64::Engine;
    let encoded = cctui_proto::adapter::BootstrapFile {
        name: crate::brief::BRIEF_FILE_NAME.to_owned(),
        content_b64: base64::engine::general_purpose::STANDARD.encode(file.as_bytes()),
    };
    let raw = crate::uploads::RawUpload {
        name: crate::brief::BRIEF_FILE_NAME.to_owned(),
        bytes: file.into(),
        content_type: Some("text/markdown".to_owned()),
    };
    (encoded, raw)
}

/// A webhook delivery's raw payload, attached to the spawn as a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Files are attached in order while they fit `budget` bytes in total; a file
/// that does not fit is left out, and so is a second one of the same name.
#[must_use]
pub fn within_budget(files: Vec<PayloadFile>, budget: usize) -> Vec<PayloadFile> {
    let mut kept: Vec<PayloadFile> = Vec::with_capacity(files.len());
    let mut used = 0usize;
    for file in files {
        let fits = used + file.bytes.len() <= budget;
        if fits && kept.iter().all(|k| k.name != file.name) {
            used += file.bytes.len();
            kept.push(file);
        }
    }
    kept
}

pub async fn payload_files(pool: &PgPool, batch_id: Uuid) -> sqlx::Result<Vec<PayloadFile>> {
    let rows: Vec<(Option<String>, serde_json::Value)> = sqlx::query_as(
        "SELECT payload->>'delivery_id', payload->'raw' FROM inbox_events \
         WHERE batch_id = $1 AND source = 'webhook' AND payload ? 'raw' ORDER BY seq",
    )
    .bind(batch_id)
    .fetch_all(pool)
    .await?;
    let files = rows
        .into_iter()
        .map(|(delivery, raw)| PayloadFile {
            name: crate::hooks::payload_file_name(delivery.as_deref().unwrap_or_default()),
            bytes: serde_json::to_vec_pretty(&raw).unwrap_or_default(),
        })
        .collect();
    Ok(within_budget(files, MAX_BATCH_FILE_BYTES))
}

fn uploads(files: Vec<PayloadFile>) -> Files {
    use base64::Engine;
    files
        .into_iter()
        .map(|file| {
            let encoded = cctui_proto::adapter::BootstrapFile {
                name: file.name.clone(),
                content_b64: base64::engine::general_purpose::STANDARD.encode(&file.bytes),
            };
            let raw = crate::uploads::RawUpload {
                name: file.name,
                bytes: file.bytes.into(),
                content_type: Some("application/json".to_owned()),
            };
            (encoded, raw)
        })
        .unzip()
}

/// A scheduled or webhook run carries its preset's name as a label, so
/// `label:` search lists the preset's history. Best-effort, like every label path.
pub async fn run_labels<S: SessionsContext>(
    state: &S,
    preset: &Preset,
    events: &[BatchEvent],
) -> Vec<String> {
    let organising = state.config().features.contains(cctui_proto::features::Feature::Organising);
    if !organising || !events.iter().any(|e| LABELLED_SOURCES.contains(&e.source.as_str())) {
        return Vec::new();
    }
    let label: sqlx::Result<Uuid> = sqlx::query_scalar(
        "INSERT INTO labels (name, color, user_id) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, lower(name)) DO UPDATE SET name = labels.name \
         RETURNING id",
    )
    .bind(&preset.name)
    .bind(RUN_LABEL_COLOR)
    .bind(preset.user_id)
    .fetch_one(state.pool())
    .await;
    match label {
        Ok(id) => vec![id.to_string()],
        Err(e) => {
            tracing::warn!(error = %e, "could not label the scheduled run");
            Vec::new()
        }
    }
}

/// Retried only when nothing reached the daemon; any other failure is checked
/// against `machine_launches` first.
async fn spawn<S: SessionsContext>(
    state: &S,
    lane: &ClaimedLane,
    preset: &Preset,
    ctx: RunAs,
    plan: &Plan,
    events: &[BatchEvent],
    files_in: Vec<PayloadFile>,
) -> sqlx::Result<Outcome> {
    let Some(batch_id) = events.first().map(|e| e.batch_id) else { return Ok(Outcome::Skip) };
    let delivered = |session_id: String, plan: &Plan| Outcome::Delivered {
        session_id,
        delivered_as: plan.delivered_as(),
    };
    if !preset.machine_live {
        return Ok(Outcome::Dead(MACHINE_GONE.to_owned()));
    }
    let text = match super::deliver::batch_text(events, crate::crypto::vault_key) {
        Ok(text) => text,
        Err(reason) => return Ok(Outcome::Dead(reason.to_owned())),
    };
    let ask = ask_of(preset, events, text);
    let told = told_children(state.pool(), plan, &ask).await?;
    let FollowupPrompt { prompt, file: brief } = spawn_prompt(state.pool(), plan, told).await?;
    let Some(mut req) = spawn_request(preset, plan, &prompt) else {
        return Ok(Outcome::Dead(MACHINE_GONE.to_owned()));
    };
    take_over(state.pool(), preset, plan, events, &mut req).await?;
    if let Some(limits) = limits_of_starter(state.pool(), batch_id).await? {
        req.spawn_capability = Some(limits);
    }
    req.env = match run_env(preset, crate::crypto::vault_key) {
        Ok(env) => env,
        Err(reason) => return Ok(Outcome::Dead(reason.to_owned())),
    };
    for label in run_labels(state, preset, events).await {
        if !req.label_ids.contains(&label) {
            req.label_ids.push(label);
        }
    }
    let (mut files, mut raw_files) = match template_files(state, preset).await {
        Ok(stored) => stored,
        Err(reason) => return Ok(Outcome::Dead(reason)),
    };
    if let Some((encoded, raw)) = brief.map(brief_upload) {
        files.insert(0, encoded);
        raw_files.insert(0, raw);
    }
    let (batch_files, batch_raw) = uploads(files_in);
    files.extend(batch_files);
    raw_files.extend(batch_raw);
    let ctx = match ctx {
        Ok(ctx) => ctx,
        Err(reason) => return Ok(Outcome::Dead(reason.to_owned())),
    };
    if (matches!(plan, Plan::Followup { .. })
        || events.iter().any(|e| e.source == "timer" && e.parent_session_id.is_some()))
        && !super::claim::batch_followup_is_fresh(events)
    {
        return Ok(Outcome::Dead(super::claim::OVERDUE.into()));
    }
    let op = match begin_followup(state.pool(), preset, plan, batch_id, &ask).await? {
        Ok(op) => op,
        Err(outcome) => return Ok(outcome),
    };
    crate::preset_runs::remember(state.pool(), batch_id, preset.id, &preset.name).await;
    let sent =
        crate::routes::spawn::try_dispatch_spawn_as(state, &ctx, req, files, raw_files, batch_id)
            .await;
    let (outcome, launched) = match sent {
        Ok((_, Json(launched))) => {
            set_spawn(state.pool(), lane.id, Some(batch_id)).await?;
            let session_id =
                launched.session_id.map_or_else(|| batch_id.to_string(), |id| id.to_string());
            (delivered(session_id, plan), Some(launched))
        }
        Err(failure) => (undelivered(state.pool(), batch_id, &failure).await?, None),
    };
    if let Some(op) = op {
        track_followup(state, op, &outcome, launched.as_ref()).await?;
    }
    Ok(outcome)
}

async fn undelivered(
    pool: &PgPool,
    batch_id: Uuid,
    failure: &crate::routes::spawn::SpawnFailure,
) -> sqlx::Result<Outcome> {
    let message = failure.message().to_owned();
    if failure.queue.is_some() {
        return Ok(Outcome::Retry(message));
    }
    Ok(match prior_launch(pool, batch_id).await? {
        Prior::None if failure.response.0.is_server_error() => Outcome::Retry(message),
        Prior::None => Outcome::Dead(message),
        Prior::Refused(detail) => Outcome::Dead(format!("the daemon refused the spawn: {detail}")),
        Prior::Launched(_) | Prior::Undelivered => Outcome::RetryKept(message),
        Prior::Awaiting => Outcome::Skip,
    })
}

/// The batch id keys the op, so a redelivered batch finds the op it started.
async fn begin_followup(
    pool: &PgPool,
    preset: &Preset,
    plan: &Plan,
    batch_id: Uuid,
    ask: &str,
) -> sqlx::Result<Result<Option<Uuid>, Outcome>> {
    use crate::followup_op::{BUSY, Begun, NewOp};
    let Plan::Followup { parent } = plan else { return Ok(Ok(None)) };
    let key = batch_id.to_string();
    let new = NewOp {
        source: parent,
        owner: Some(preset.user_id),
        key: &key,
        reason: cctui_proto::api::followup::FollowupReason::Inbox,
        instruction: ask,
        archive_source: false,
        command_id: batch_id,
    };
    Ok(match crate::followup_op::begin(pool, &new).await? {
        Begun::Started(op) => Ok(Some(op.id)),
        Begun::NoSource => Ok(None),
        Begun::Busy(_) => Err(Outcome::Skip),
        Begun::Existing(op) => Err(Outcome::Retry(op.error.unwrap_or_else(|| BUSY.to_owned()))),
    })
}

/// A spawn that may still have landed keeps its op waiting for the registration.
async fn track_followup<S: SessionsContext>(
    state: &S,
    op: Uuid,
    outcome: &Outcome,
    launched: Option<&cctui_proto::api::SpawnResponse>,
) -> sqlx::Result<()> {
    match (outcome, launched) {
        (_, Some(launched)) => crate::followup_op::launched(state, op, launched).await,
        (Outcome::RetryKept(_) | Outcome::Skip, None) => {
            crate::followup_op::watch(state, op);
            Ok(())
        }
        (Outcome::Retry(error) | Outcome::Dead(error), None) => {
            crate::followup_op::fail(state, op, error).await.map(|_| ())
        }
        (Outcome::Delivered { .. } | Outcome::Sent { .. }, None) => {
            crate::followup_op::fail(state, op, UNDELIVERED).await.map(|_| ())
        }
    }
}

/// Containers are one-shot: every batch is its own dispatch, keyed by
/// `batch_id` so the dispatcher's dedup absorbs a redelivery.
async fn dispatch<S: SessionsContext>(
    state: &S,
    preset: &Preset,
    ctx: RunAs,
    events: &[BatchEvent],
    batch_id: Uuid,
) -> Outcome {
    let Some(dispatcher) = preset.dispatcher_name.clone() else {
        return Outcome::Dead(DISPATCHER_GONE.to_owned());
    };
    let text = match super::deliver::batch_text(events, crate::crypto::vault_key) {
        Ok(text) => text,
        Err(reason) => return Outcome::Dead(reason.to_owned()),
    };
    let ctx = match ctx {
        Ok(ctx) => ctx,
        Err(reason) => return Outcome::Dead(reason.to_owned()),
    };
    let env = match run_env(preset, crate::crypto::vault_key) {
        Ok(env) => env,
        Err(reason) => return Outcome::Dead(reason.to_owned()),
    };
    let mut req = dispatch_request(preset, dispatcher, batch_id, &instruction(preset, &text), &env);
    req.label_ids = run_labels(state, preset, events).await;
    match limits_of_starter(state.pool(), batch_id).await {
        Ok(Some(limits)) => req.payload["spawn_capability"] = serde_json::json!(limits),
        Ok(None) => {}
        Err(e) => return Outcome::Retry(e.to_string()),
    }
    crate::preset_runs::remember(state.pool(), batch_id, preset.id, &preset.name).await;
    match state.execute_preset_dispatch(&ctx, req).await {
        Ok((_, Json(done))) => {
            Outcome::Delivered { session_id: done.session_id, delivered_as: "dispatch" }
        }
        Err((code, Json(e))) if code.is_server_error() => Outcome::RetryKept(e.error),
        Err((_, Json(e))) => Outcome::Dead(e.error),
    }
}

/// A previous launch takes precedence over a fresh reuse decision.
async fn reconcile_launch(
    pool: &PgPool,
    lane_id: Uuid,
    batch_id: Uuid,
    fallback: &'static str,
) -> sqlx::Result<Option<Outcome>> {
    Ok(match prior_launch(pool, batch_id).await? {
        Prior::Launched(session_id) => {
            let followup: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM session_followup_ops WHERE command_id = $1 AND reason = 'inbox')",
            )
            .bind(batch_id)
            .fetch_one(pool)
            .await?;
            set_spawn(pool, lane_id, Some(batch_id)).await?;
            Some(Outcome::Delivered {
                session_id,
                delivered_as: if followup { "followup" } else { fallback },
            })
        }
        Prior::Refused(detail) => {
            Some(Outcome::Dead(format!("the daemon refused the spawn: {detail}")))
        }
        Prior::Undelivered => Some(Outcome::Retry(UNDELIVERED.to_owned())),
        Prior::Awaiting => Some(Outcome::Skip),
        Prior::None => None,
    })
}

pub async fn deliver<S: SessionsContext>(
    state: &S,
    lane: &ClaimedLane,
    preset_id: Uuid,
    events: &[BatchEvent],
) -> sqlx::Result<Outcome> {
    let Some(batch_id) = events.first().map(|e| e.batch_id) else { return Ok(Outcome::Skip) };
    if let Some(outcome) = reconcile_launch(state.pool(), lane.id, batch_id, "spawn").await? {
        return Ok(outcome);
    }
    let Some((preset, ctx)) = load_run(state.pool(), preset_id).await? else {
        return Ok(Outcome::Dead(PRESET_GONE.to_owned()));
    };
    if matches!(ctx, Err(RESAVED)) {
        return Ok(Outcome::Retry(RESAVED.to_owned()));
    }
    let preset = match opened(preset, crate::crypto::vault_key) {
        Ok(preset) => preset,
        Err(reason) => return Ok(Outcome::Dead(reason.to_owned())),
    };
    if preset.machine_id.is_none() {
        if events.iter().any(|e| e.source == "timer" && e.parent_session_id.is_some())
            && !super::claim::batch_followup_is_fresh(events)
        {
            return Ok(Outcome::Skip);
        }
        return Ok(dispatch(state, &preset, ctx, events, batch_id).await);
    }
    let current = match resolve(state.pool(), lane).await? {
        Resolved::Wait => return Ok(Outcome::Skip),
        Resolved::Session(current) => current,
    };
    let on_stale = OnStale::parse(&preset.on_stale).unwrap_or_default();
    let files = payload_files(state.pool(), batch_id).await?;
    let planned = plan(preset.fresh_secs, on_stale, current.as_ref(), parent_override(events));
    match with_files(planned, on_stale, !files.is_empty()) {
        Plan::Reply(session_id) => match ctx {
            Ok(ctx) if ctx.has(crate::auth::Scope::Spawn) => {
                Ok(super::deliver::reply(state, Some(&ctx), &session_id, events).await)
            }
            Ok(_) => Ok(Outcome::Dead(NO_SPAWN.to_owned())),
            Err(reason) => Ok(Outcome::Dead(reason.to_owned())),
        },
        plan => spawn(state, lane, &preset, ctx, &plan, events, files).await,
    }
}
