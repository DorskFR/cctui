use cctui_server_kernel::store::chosen_mode;
use std::collections::HashSet;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use cctui_proto::adapter::RemoveInitiator;
use cctui_proto::api::SpawnResponse;
use cctui_proto::api::followup::{
    FollowupReason, FollowupRequest, FollowupResponse, FollowupState, IDEMPOTENCY_KEY_MAX,
};
use cctui_proto::ws::ServerEvent;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::events::Actor;
use crate::followup::FollowupPrompt;
use crate::handover::Superseded;
use crate::inbox::preset::{MACHINE_GONE, Plan, Prior, REGISTER_WAIT_SECS, prior_launch};
use crate::ports::SessionsBlobs;
use crate::routes::spawn::SpawnFailure;

pub const BUSY: &str = "a follow-up of this session is in progress";
pub const NOT_REGISTERED: &str = "the follow-up session did not register in time";
pub const CANCELLED: &str = "the queued follow-up was cancelled";
pub const PINNED: &str = "the session is pinned, so it was not archived";
const WATCH_EVERY: Duration = Duration::from_millis(500);
const SWEEP_GRACE_SECS: i64 = 60;

macro_rules! op_columns {
    () => {
        "id, source_session_id, owner_id, reason, instruction, archive_source, command_id, \
         target_session_id, state, error, archive_error, archived, registered_at, \
         queued_session_id"
    };
}

/// Claimed, and neither archived nor told why not: its holder is gone. After an
/// hour the user has seen the open session and may be using it.
macro_rules! half_settled {
    () => {
        "archive_source AND NOT archived AND archive_error IS NULL \
         AND settled_at < now() - interval '5 minutes' \
         AND registered_at > now() - interval '1 hour'"
    };
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Op {
    pub id: Uuid,
    pub source_session_id: String,
    pub owner_id: Option<Uuid>,
    pub reason: String,
    pub instruction: String,
    pub archive_source: bool,
    pub command_id: Uuid,
    pub target_session_id: Option<String>,
    pub state: String,
    pub error: Option<String>,
    pub archive_error: Option<String>,
    pub archived: bool,
    pub registered_at: Option<DateTime<Utc>>,
    pub queued_session_id: Option<String>,
}

impl Op {
    #[must_use]
    pub fn state(&self) -> FollowupState {
        FollowupState::parse(&self.state).unwrap_or(FollowupState::Failed)
    }

    #[must_use]
    pub fn reason(&self) -> FollowupReason {
        FollowupReason::parse(&self.reason).unwrap_or(FollowupReason::Manual)
    }

    #[must_use]
    pub fn response(&self) -> FollowupResponse {
        FollowupResponse {
            followup_id: self.id,
            from: self.source_session_id.clone(),
            to: self.target_session_id.clone(),
            state: self.state(),
            error: self.error.clone(),
            queued_session_id: self
                .queued_session_id
                .clone()
                .filter(|_| self.state() == FollowupState::Queued),
        }
    }
}

#[must_use]
pub const fn reason_name(reason: FollowupReason) -> &'static str {
    match reason {
        FollowupReason::Cold => "cold",
        FollowupReason::Manual => "manual",
        FollowupReason::Auto => "auto",
        FollowupReason::Inbox => "inbox",
    }
}

#[derive(Debug, Clone)]
pub struct NewOp<'a> {
    pub source: &'a str,
    pub owner: Option<Uuid>,
    pub key: &'a str,
    pub reason: FollowupReason,
    pub instruction: &'a str,
    pub archive_source: bool,
    pub command_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begun {
    Started(Op),
    Existing(Op),
    Busy(Op),
    NoSource,
}

pub async fn op_by_key(pool: &PgPool, source: &str, key: &str) -> sqlx::Result<Option<Op>> {
    sqlx::query_as(concat!(
        "SELECT ",
        op_columns!(),
        " FROM session_followup_ops WHERE source_session_id = $1 AND idempotency_key = $2"
    ))
    .bind(source)
    .bind(key)
    .fetch_optional(pool)
    .await
}

async fn pending_op(pool: &PgPool, source: &str) -> sqlx::Result<Option<Op>> {
    sqlx::query_as(concat!(
        "SELECT ",
        op_columns!(),
        " FROM session_followup_ops WHERE source_session_id = $1 AND state IN ('pending', 'queued')"
    ))
    .bind(source)
    .fetch_optional(pool)
    .await
}

pub async fn load(pool: &PgPool, id: Uuid) -> sqlx::Result<Option<Op>> {
    sqlx::query_as(concat!("SELECT ", op_columns!(), " FROM session_followup_ops WHERE id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn begin(pool: &PgPool, new: &NewOp<'_>) -> sqlx::Result<Begun> {
    for _ in 0..3 {
        let inserted: Option<Op> = sqlx::query_as(concat!(
            "INSERT INTO session_followup_ops (source_session_id, owner_id, idempotency_key, \
                 reason, instruction, archive_source, command_id) \
             SELECT $1, $2, $3, $4, $5, $6, $7 \
              WHERE EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
             ON CONFLICT DO NOTHING RETURNING ",
            op_columns!()
        ))
        .bind(new.source)
        .bind(new.owner)
        .bind(new.key)
        .bind(reason_name(new.reason))
        .bind(new.instruction)
        .bind(new.archive_source)
        .bind(new.command_id)
        .fetch_optional(pool)
        .await?;
        if let Some(op) = inserted {
            return Ok(Begun::Started(op));
        }
        if let Some(op) = op_by_key(pool, new.source, new.key).await? {
            return Ok(Begun::Existing(op));
        }
        if let Some(op) = pending_op(pool, new.source).await? {
            return Ok(Begun::Busy(op));
        }
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1)")
                .bind(new.source)
                .fetch_one(pool)
                .await?;
        if !exists {
            return Ok(Begun::NoSource);
        }
    }
    Err(sqlx::Error::Protocol("the follow-up kept racing another one of its session".into()))
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn in_progress(pool: &PgPool, session_id: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM session_followup_ops \
         WHERE source_session_id = $1 AND state IN ('pending', 'queued'))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn refuse_while_pending(pool: &PgPool, session_id: &str) -> Result<(), AppError> {
    if in_progress(pool, session_id).await? {
        return Err(AppError::conflict(BUSY));
    }
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn launched<S: SessionsContext>(
    state: &S,
    id: Uuid,
    launched: &SpawnResponse,
) -> sqlx::Result<()> {
    let spawn_key = launched.session_id.unwrap_or(launched.command_id).to_string();
    sqlx::query(
        "UPDATE session_followup_ops SET spawn_key = $2, \
             target_session_id = COALESCE(target_session_id, $3), updated_at = now() \
         WHERE id = $1",
    )
    .bind(id)
    .bind(&spawn_key)
    .bind(launched.session_id.map(|s| s.to_string()))
    .execute(state.pool())
    .await?;
    watch(state, id);
    Ok(())
}

/// The registering session takes over the pending op its spawn started.
/// Matched by the spawn key it echoes or through its launch row, so a daemon
/// faster than [`launched`] still resolves.
pub async fn claim(pool: &PgPool, session_id: &str, spawn_key: Option<&str>) {
    crate::auto_followup::claim_intent(pool, session_id, spawn_key).await;
    let key = spawn_key.unwrap_or(session_id);
    let claimed: sqlx::Result<Option<(Uuid, String, String)>> = sqlx::query_as(
        "UPDATE session_followup_ops SET state = 'registered', target_session_id = $1, \
             registered_at = now(), updated_at = now() \
         WHERE state = 'pending' AND source_session_id <> $1 \
           AND (spawn_key IN ($1, $2) OR command_id IN ( \
                SELECT command_id FROM machine_launches \
                 WHERE session_id IN ($1, $2) OR registered_session_id = $1)) \
         RETURNING id, reason, instruction",
    )
    .bind(session_id)
    .bind(key)
    .fetch_optional(pool)
    .await;
    let (id, reason, instruction) = match claimed {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "follow-up op claim failed");
            return;
        }
    };
    if let Err(e) = sqlx::query(
        "UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) || jsonb_build_object( \
             'followup_reason', $2::text, 'followup_instruction', $3::text, \
             'followup_id', $4::text) \
         WHERE id = $1",
    )
    .bind(session_id)
    .bind(&reason)
    .bind(&instruction)
    .bind(id.to_string())
    .execute(pool)
    .await
    {
        tracing::warn!(%session_id, followup = %id, error = %e, "could not mark the follow-up");
    }
}

/// A durable launch can still register after a timeout. Only a confirmed
/// delivery failure makes its pending follow-up eligible for timeout cleanup.
macro_rules! followup_launch_resolved_sql {
    () => {
        "NOT EXISTS (SELECT 1 FROM machine_launches ml \
           WHERE ml.command_id = session_followup_ops.command_id \
             AND (ml.state IN ('prepared', 'delivered', 'accepted', 'registered') OR \
                  (ml.state = 'delivery_failed' AND ml.detail = $3)))"
    };
}

pub async fn fail<S: SessionsContext>(
    state: &S,
    id: Uuid,
    error: &str,
) -> sqlx::Result<Option<Op>> {
    let failed: Option<Op> = sqlx::query_as(concat!(
        "UPDATE session_followup_ops SET state = 'failed', error = $2, settled_at = now(), \
             updated_at = now() \
         WHERE id = $1 AND state IN ('pending', 'queued') \
           AND ($2 <> $4 OR ",
        followup_launch_resolved_sql!(),
        ") RETURNING ",
        op_columns!()
    ))
    .bind(id)
    .bind(error)
    .bind(cctui_server_kernel::dispatch_types::LAUNCH_NEVER_ANSWERED)
    .bind(NOT_REGISTERED)
    .fetch_optional(state.pool())
    .await?;
    if let Some(op) = &failed {
        publish_failed(state, op);
        settle_messages(state).await;
    }
    Ok(failed)
}

/// The daemon refused the op's spawn: fail it now with the daemon's reason
/// instead of waiting out the registration timeout.
pub async fn fail_launch<S: SessionsContext>(
    state: &S,
    command_id: Uuid,
    error: &str,
) -> sqlx::Result<Option<Op>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM session_followup_ops WHERE command_id = $1 AND state = 'pending'",
    )
    .bind(command_id)
    .fetch_optional(state.pool())
    .await?;
    match id {
        Some(id) => fail(state, id, error).await,
        None => Ok(None),
    }
}

/// The queued follow-ups `queued_session_ids` hold, failed with `error`.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn fail_queued<S: SessionsContext>(
    state: &S,
    queued_session_ids: &[String],
    error: &str,
) -> sqlx::Result<()> {
    if queued_session_ids.is_empty() {
        return Ok(());
    }
    let failed: Vec<Op> = sqlx::query_as(concat!(
        "UPDATE session_followup_ops SET state = 'failed', error = $2, settled_at = now(), \
             updated_at = now() \
         WHERE queued_session_id = ANY($1) AND state = 'queued' RETURNING ",
        op_columns!()
    ))
    .bind(queued_session_ids)
    .bind(error)
    .fetch_all(state.pool())
    .await?;
    for op in &failed {
        publish_failed(state, op);
    }
    settle_messages(state).await;
    Ok(())
}

/// The queued follow-up `queued_session_id` holds, pending again under a fresh
/// command id for the launch about to go out.
pub async fn dequeue(pool: &PgPool, queued_session_id: &str) -> sqlx::Result<Option<Op>> {
    sqlx::query_as(concat!(
        "UPDATE session_followup_ops SET state = 'pending', command_id = gen_random_uuid(), \
             dispatched_at = now(), updated_at = now() \
         WHERE queued_session_id = $1 AND state = 'queued' RETURNING ",
        op_columns!()
    ))
    .bind(queued_session_id)
    .fetch_optional(pool)
    .await
}

/// A dequeued op's launch went out, or it did not and the op waits again.
pub async fn queued_dispatched<S: SessionsContext>(
    state: &S,
    id: Uuid,
    spawned: Option<&SpawnResponse>,
) {
    let done = match spawned {
        Some(spawned) => launched(state, id, spawned).await,
        None => sqlx::query(
            "UPDATE session_followup_ops SET state = 'queued', updated_at = now() \
             WHERE id = $1 AND state = 'pending'",
        )
        .bind(id)
        .execute(state.pool())
        .await
        .map(|_| ()),
    };
    if let Err(e) = done {
        tracing::warn!(followup = %id, error = %e, "recording the queued follow-up's launch");
    }
}

fn publish_failed<S: SessionsContext>(state: &S, op: &Op) {
    tracing::info!(followup = %op.id, from = %op.source_session_id, "follow-up failed");
    state.bus().publish_server(ServerEvent::FollowupFailed {
        followup_id: op.id,
        from: op.source_session_id.clone(),
        reason: op.reason(),
        instruction: op.instruction.clone(),
        error: op.error.clone().unwrap_or_default(),
    });
}

async fn archive_source<S: SessionsContext>(state: &S, op: &Op) -> Superseded {
    let (initiator, actor) = match (op.reason(), op.owner_id) {
        (FollowupReason::Cold | FollowupReason::Manual, Some(owner)) => {
            (RemoveInitiator::User, Actor::User(owner))
        }
        _ => (RemoveInitiator::Automatic, Actor::System),
    };
    let to = op.target_session_id.as_deref().unwrap_or_default();
    crate::handover::archive_superseded(state, &op.source_session_id, to, initiator, actor).await
}

/// Claims the op first, so a watcher and the sweep never both archive or announce.
///
/// A claim whose holder died before it left a result runs out.
pub async fn settle<S: SessionsContext>(state: &S, id: Uuid) -> sqlx::Result<bool> {
    let claimed: Option<Op> = sqlx::query_as(concat!(
        "UPDATE session_followup_ops SET settled_at = now(), updated_at = now() \
         WHERE id = $1 AND state = 'registered' \
           AND (settled_at IS NULL OR (",
        half_settled!(),
        ")) RETURNING ",
        op_columns!()
    ))
    .bind(id)
    .fetch_optional(state.pool())
    .await?;
    let Some(op) = claimed else { return Ok(false) };
    let Superseded { archived, error: archive_error, children } =
        if op.archive_source { archive_source(state, &op).await } else { Superseded::default() };
    sqlx::query(
        "UPDATE session_followup_ops SET archived = $2, archive_error = $3, updated_at = now() \
         WHERE id = $1",
    )
    .bind(op.id)
    .bind(archived)
    .bind(&archive_error)
    .execute(state.pool())
    .await?;
    let to = op.target_session_id.clone().unwrap_or_default();
    tracing::info!(followup = %op.id, from = %op.source_session_id, %to, archived, "superseded");
    announce_room(state, &to).await;
    state.bus().publish_server(ServerEvent::SessionSuperseded {
        followup_id: op.id,
        from: op.source_session_id.clone(),
        to,
        reason: op.reason(),
        instruction: op.instruction.clone(),
        archived,
        archive_error,
        children,
        at: op.registered_at.unwrap_or_else(Utc::now),
    });
    Ok(true)
}

async fn announce_room<S: SessionsContext>(state: &S, session: &str) {
    let rooms: sqlx::Result<Vec<(Uuid, Uuid)>> = sqlx::query_as(
        "SELECT sr.room_id, s.user_id FROM sessions s \
           JOIN session_rooms sr ON sr.session_id = s.id \
          WHERE s.id = $1 AND s.user_id IS NOT NULL",
    )
    .bind(session)
    .fetch_all(state.pool())
    .await;
    match rooms {
        Ok(rooms) => {
            for (room_id, user_id) in rooms {
                state.bus().publish_server(ServerEvent::RoomMembers { room_id, user_id });
            }
        }
        Err(e) => tracing::warn!(%session, error = %e, "follow-up room lookup failed"),
    }
}

/// The follow-up the spawn dialog launched is there: archive its source.
///
/// Not awaited: the caller is the daemon's event loop.
/// [`sweep`] finishes it when this process ends first.
pub fn launched_from_dialog<S: SessionsContext>(state: &S, op: Uuid) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(e) = settle(&state, op).await {
            tracing::warn!(followup = %op, error = %e, "settling the dialog's follow-up failed");
        }
    });
}

/// Poll the op until it registers or the spawn timeout passes. The daemon may
/// register on another replica, so the row, not this process, is the signal.
pub fn watch<S: SessionsContext>(state: &S, id: Uuid) {
    let state = state.clone();
    let wait = Duration::from_secs(REGISTER_WAIT_SECS.unsigned_abs());
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            match load(state.pool(), id).await {
                Ok(Some(op)) if op.state() == FollowupState::Registered => {
                    if let Err(e) = settle(&state, id).await {
                        tracing::warn!(followup = %id, error = %e, "settling the follow-up failed");
                    }
                    return;
                }
                Ok(Some(op)) if op.state() == FollowupState::Pending => {}
                Ok(_) => return,
                Err(e) => tracing::warn!(followup = %id, error = %e, "follow-up poll failed"),
            }
            if tokio::time::Instant::now() >= deadline {
                if let Err(e) = fail(&state, id, NOT_REGISTERED).await {
                    tracing::warn!(followup = %id, error = %e, "failing the follow-up failed");
                }
                return;
            }
        }
    });
}

#[tracing::instrument(target = "otel", skip_all)]
async fn settle_messages<S: SessionsContext>(state: &S) {
    if let Err(e) = crate::scheduled_messages::settle_lost(state).await {
        tracing::warn!(error = %e, "scheduled messages of failed follow-ups");
    }
}

/// Finishes the ops whose watcher died with its replica.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    let timed_out: sqlx::Result<Vec<Op>> = sqlx::query_as(concat!(
        "UPDATE session_followup_ops SET state = 'failed', error = $2, settled_at = now(), \
             updated_at = now() \
         WHERE state = 'pending' \
           AND COALESCE(dispatched_at, created_at) < now() - $1::bigint * interval '1 second' \
           AND ",
        followup_launch_resolved_sql!(),
        " RETURNING ",
        op_columns!()
    ))
    .bind(REGISTER_WAIT_SECS + SWEEP_GRACE_SECS)
    .bind(NOT_REGISTERED)
    .bind(cctui_server_kernel::dispatch_types::LAUNCH_NEVER_ANSWERED)
    .fetch_all(state.pool())
    .await;
    match timed_out {
        Ok(ops) => {
            for op in &ops {
                publish_failed(state, op);
            }
        }
        Err(e) => tracing::warn!(error = %e, "follow-up op sweep failed"),
    }
    settle_messages(state).await;
    let unsettled: sqlx::Result<Vec<Uuid>> = sqlx::query_scalar(concat!(
        "SELECT id FROM session_followup_ops \
         WHERE state = 'registered' \
           AND ((settled_at IS NULL \
                 AND registered_at < now() - $1::bigint * interval '1 second') \
                OR (",
        half_settled!(),
        "))"
    ))
    .bind(SWEEP_GRACE_SECS)
    .fetch_all(state.pool())
    .await;
    for id in unsettled.unwrap_or_default() {
        if let Err(e) = settle(state, id).await {
            tracing::warn!(followup = %id, error = %e, "settling a left-over follow-up failed");
        }
    }
}

/// The parent's name with its trailing counter bumped, or ` 2` appended. Only
/// a name the user set carries over.
#[must_use]
pub fn followup_name(name: Option<&str>, user_named: bool) -> Option<String> {
    let name = name.map(str::trim).filter(|n| user_named && !n.is_empty())?;
    if let Some((head, n)) = name.rsplit_once(' ')
        && !head.is_empty()
        && !head.ends_with(char::is_whitespace)
        && (1..=3).contains(&n.len())
        && !n.starts_with('0')
        && n.bytes().all(|b| b.is_ascii_digit())
        && let Ok(count) = n.parse::<u32>()
    {
        return Some(format!("{head} {}", count + 1));
    }
    Some(format!("{name} 2"))
}

/// [`followup_name`], counted on past the names of the owner's open sessions.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
async fn free_name(
    pool: &PgPool,
    owner: Uuid,
    name: Option<&str>,
    user_named: bool,
) -> sqlx::Result<Option<String>> {
    let Some(mut next) = followup_name(name, user_named) else { return Ok(None) };
    let taken: HashSet<String> = sqlx::query_scalar(
        "SELECT session_name FROM sessions WHERE user_id = $1 AND session_name IS NOT NULL \
           AND status <> 'archived' AND ended_at IS NULL",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    while taken.contains(&next) {
        let Some(after) = followup_name(Some(&next), true) else { break };
        next = after;
    }
    Ok(Some(next))
}

#[derive(Debug, Default, sqlx::FromRow)]
struct Carried {
    session_name: Option<String>,
    user_named: bool,
    effort: Option<String>,
    service_tier: Option<String>,
    archive_when_done: bool,
    label_ids: Vec<String>,
}

impl Carried {
    /// `automatic`: cctui goes on by itself. A session a person goes on with is
    /// theirs again and must not vanish once it is done.
    fn onto(self, req: &mut cctui_proto::api::SpawnRequest, automatic: bool) {
        req.effort = self.effort;
        req.service_tier = self.service_tier;
        req.auto_archive = automatic && self.archive_when_done;
        req.label_ids = self.label_ids;
    }
}

/// A session is to be archived when done only while the wish of its launch
/// stands: not once it was, not when armed later for one more turn, and not when
/// cctui itself waits to archive it behind its follow-up.
#[tracing::instrument(target = "otel", skip_all)]
async fn carried(pool: &PgPool, source: &str) -> sqlx::Result<Carried> {
    let found: Option<Carried> = sqlx::query_as(
        "SELECT s.session_name, COALESCE(s.metadata->>'name_source', '') = 'user' AS user_named, \
                s.effort, \
                (SELECT o.service_tier FROM session_overrides o WHERE o.session_key = s.id) \
                    AS service_tier, \
                COALESCE(s.metadata->>'auto_archive' = 'true' \
                         AND s.metadata->>'auto_archive_armed_at' IS NULL \
                         AND s.metadata->>'superseded' IS NULL, false) \
                    AS archive_when_done, \
                ARRAY(SELECT l.label_id::text FROM session_labels l \
                      WHERE l.session_id = s.id ORDER BY l.created_at) AS label_ids \
         FROM sessions s WHERE s.id = $1",
    )
    .bind(source)
    .fetch_optional(pool)
    .await?;
    Ok(found.unwrap_or_default())
}

/// The effort, speed and labels of `source`, for a follow-up with no settings of
/// its own, and for an `automatic` one whether it is archived when done.
pub async fn carry_settings(
    pool: &PgPool,
    source: &str,
    req: &mut cctui_proto::api::SpawnRequest,
    automatic: bool,
) -> sqlx::Result<()> {
    carried(pool, source).await?.onto(req, automatic);
    Ok(())
}

/// The source's spawn limits, if it runs under any: a follow-up is no way out of
/// them. A session without any gets what the machine grants now.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn limits_of(
    pool: &PgPool,
    source: &str,
) -> sqlx::Result<Option<cctui_proto::api::SpawnCapability>> {
    let cap = cctui_server_kernel::store::spawn_capabilities::get(pool, source).await?;
    Ok(cap
        .filter(|c| {
            c.tree_root.is_some()
                || c.max_children.is_some()
                || c.max_budget_usd.is_some()
                || c.max_tree_budget_usd.is_some()
                || c.max_depth != Some(cctui_proto::api::DEFAULT_MAX_DEPTH)
        })
        .map(|mut c| {
            // Of a root it only repeats the mode it was launched in, which the
            // user may have changed since; the launch sets it anew.
            if c.tree_root.is_none() {
                c.max_permission_mode = None;
            }
            // Granted to the source for its own work, not to the user's follow-up.
            c.budget_usd = None;
            c
        }))
}

/// Gives a follow-up whose request names no limits those of its source: the
/// dialog has no field for them.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn keep_limits(
    pool: &PgPool,
    req: &mut cctui_proto::api::SpawnRequest,
) -> sqlx::Result<()> {
    if req.spawn_capability.is_none()
        && let Some(source) = crate::followup::parent_of(req)
    {
        let limits = limits_of(pool, source).await?;
        req.spawn_capability = limits;
    }
    Ok(())
}

fn ask(instruction: &str) -> String {
    match instruction.trim() {
        "" => crate::followup::DEFAULT_INSTRUCTION.to_owned(),
        ask => ask.to_owned(),
    }
}

type Prepared = (
    cctui_proto::api::SpawnRequest,
    Vec<cctui_proto::adapter::BootstrapFile>,
    Vec<crate::uploads::RawUpload>,
);

pub const UNCARRIED: &str =
    "These files were attached in the previous session but could not be carried over:";

pub struct Found {
    pub name: String,
    pub bytes: Vec<u8>,
    pub content_type: Option<String>,
}

#[derive(Default)]
pub struct Collected {
    pub text: String,
    pub found: Vec<Found>,
    pub kept: Vec<String>,
    pub lost: Vec<String>,
}

#[derive(Default)]
pub struct Carry {
    pub instruction: String,
    pub files: Vec<cctui_proto::adapter::BootstrapFile>,
    pub raw: Vec<crate::uploads::RawUpload>,
}

async fn stored_upload<B: SessionsBlobs>(
    pool: &PgPool,
    source: &str,
    rows: &[crate::routes::attachments::SessionAttachment],
    name: &str,
) -> Option<Found> {
    let row = rows.iter().rev().find(|r| r.name == name)?;
    match B::fetch_session_blob(pool, source, &row.hash).await {
        Ok(found) => found.map(|(_, bytes)| Found {
            name: name.to_owned(),
            bytes,
            content_type: row.content_type.clone(),
        }),
        Err(e) => {
            tracing::warn!(%source, %name, error = %e, "follow-up attachment fetch failed");
            None
        }
    }
}

/// `None` when the instruction lists no attachments.
#[tracing::instrument(target = "otel", skip_all)]
async fn collect_attachments<B: SessionsBlobs>(
    pool: &PgPool,
    source: &str,
    instruction: &str,
) -> Option<Collected> {
    let block = crate::followup::split_attached(instruction)?;
    let rows = crate::routes::attachments::list_session_attachments(pool, source)
        .await
        .inspect_err(|e| tracing::warn!(%source, error = %e, "follow-up attachments lookup failed"))
        .unwrap_or_default();
    let mut collected = Collected { text: block.text, ..Collected::default() };
    for path in block.paths {
        let Some(name) = crate::followup::upload_of(&path, source) else {
            collected.kept.push(path);
            continue;
        };
        if collected.found.iter().any(|f| f.name == name)
            || collected.lost.iter().any(|l| l == name)
        {
            continue;
        }
        match stored_upload::<B>(pool, source, &rows, name).await {
            Some(found) => collected.found.push(found),
            None => collected.lost.push(name.to_owned()),
        }
    }
    Some(collected)
}

/// What fits `caps` beside the brief is carried, in order; the rest is named.
///
/// The daemon lists carried files under the child's own dir, so their paths
/// leave the text.
#[must_use]
pub fn fit_attachments(
    collected: Collected,
    caps: crate::uploads::UploadCaps,
    brief_bytes: Option<usize>,
) -> Carry {
    use base64::Engine;
    let Collected { mut text, found, kept, mut lost } = collected;
    let mut files_left = u64::from(caps.max_files).saturating_sub(u64::from(brief_bytes.is_some()));
    let mut bytes_left = caps.max_total_bytes.saturating_sub(brief_bytes.map_or(0, |b| b as u64));
    let mut carry = Carry::default();
    for file in found {
        let size = file.bytes.len() as u64;
        if files_left == 0 || size > caps.max_file_bytes || size > bytes_left {
            lost.push(file.name);
            continue;
        }
        files_left -= 1;
        bytes_left -= size;
        carry.files.push(cctui_proto::adapter::BootstrapFile {
            name: file.name.clone(),
            content_b64: base64::engine::general_purpose::STANDARD.encode(&file.bytes),
        });
        carry.raw.push(crate::uploads::RawUpload {
            name: file.name,
            bytes: file.bytes.into(),
            content_type: file.content_type,
        });
    }
    if !kept.is_empty() {
        text = format!("{text}\n\n{}", crate::followup::attached_block(&kept));
    }
    if !lost.is_empty() {
        let list: Vec<String> = lost.iter().map(|n| format!("- {n}")).collect();
        text = format!("{text}\n\n{UNCARRIED}\n{}", list.join("\n"));
    }
    carry.instruction = text;
    carry
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn prepare<B: SessionsBlobs>(
    pool: &PgPool,
    ctx: &AuthContext,
    op: &Op,
    caps: crate::uploads::UploadCaps,
) -> Result<Prepared, AppError> {
    let (source, instruction) = (op.source_session_id.as_str(), op.instruction.as_str());
    let owner = crate::authz::session_owner(source, pool).await?.unwrap_or(ctx.user_id);
    // Whose pools and accounts the launch looks up.
    let launcher = ctx.owner_filter().unwrap_or(owner);
    let Some(target) = crate::inbox::preset::from_session(pool, launcher, source).await? else {
        return Err(AppError::not_found("session not found"));
    };
    if !target.machine_live {
        return Err(AppError::conflict(MACHINE_GONE));
    }
    let chain =
        crate::followup::chain_brief(pool, crate::brief::Reader::Caller(ctx), source).await?;
    let brief_bytes = chain.as_ref().and_then(|c| {
        crate::brief::followup_envelope(c.sessions.as_deref().unwrap_or_default())
            .file
            .map(|f| f.len())
    });
    let carry = collect_attachments::<B>(pool, source, instruction).await.map_or_else(
        || Carry { instruction: instruction.to_owned(), ..Carry::default() },
        |collected| fit_attachments(collected, caps, brief_bytes),
    );
    let mut ask = ask(&carry.instruction);
    if op.archive_source {
        ask = crate::handover::brief::in_front(pool, source, &ask).await;
    }
    let FollowupPrompt { prompt, file } = match chain {
        Some(chain) => crate::followup::followup_from_brief(&chain, &ask),
        None => FollowupPrompt { prompt: ask, file: None },
    };
    let plan = Plan::Followup { parent: source.to_owned() };
    let Some(mut req) = crate::inbox::preset::spawn_request(&target, &plan, &prompt) else {
        return Err(AppError::conflict(MACHINE_GONE));
    };
    let carried = carried(pool, source).await?;
    req.name = free_name(pool, owner, carried.session_name.as_deref(), carried.user_named).await?;
    carried.onto(&mut req, op.reason() == FollowupReason::Auto);
    req.spawn_capability = limits_of(pool, source).await?;
    let (mut files, mut raw): (Vec<_>, Vec<_>) =
        file.map(crate::inbox::preset::brief_upload).into_iter().unzip();
    files.extend(carry.files);
    raw.extend(carry.raw);
    Ok((req, files, raw))
}

/// Only a follow-up the user asked for waits for an offline machine.
const fn queues_offline(reason: FollowupReason) -> bool {
    matches!(reason, FollowupReason::Cold | FollowupReason::Manual)
}

enum Launch {
    Spawned(SpawnResponse),
    Awaiting(Option<String>),
    Queued(Op),
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn launch<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    op: &Op,
) -> Result<Launch, SpawnFailure> {
    let caps = state.cached_upload_caps();
    let (req, files, raw) = prepare::<S>(state.pool(), ctx, op, caps).await?;
    let queueable = queues_offline(op.reason())
        .then(|| (req.clone(), crate::routes::spawn::copy_uploads(&raw)));
    let failure = match crate::routes::spawn::try_dispatch_spawn_as(
        state,
        ctx,
        req,
        files,
        raw,
        op.command_id,
    )
    .await
    {
        Ok((_, Json(launched))) => return Ok(Launch::Spawned(launched)),
        Err(failure) => failure,
    };
    if failure.queue.is_none() {
        match prior_launch(state.pool(), op.command_id).await {
            Ok(Prior::Launched(session)) => return Ok(Launch::Awaiting(Some(session))),
            Ok(Prior::Awaiting) => return Ok(Launch::Awaiting(None)),
            Err(error) => {
                tracing::warn!(followup = %op.id, %error, "follow-up launch result is uncertain");
                return Ok(Launch::Awaiting(None));
            }
            Ok(Prior::None | Prior::Refused(_) | Prior::Undelivered) => {}
        }
    }
    let (Some(target), Some((req, raw))) = (failure.queue, queueable) else { return Err(failure) };
    match queue(state, ctx, op, target, &req, &raw).await {
        Ok(queued) => Ok(Launch::Queued(queued)),
        Err(e) => {
            tracing::warn!(followup = %op.id, error = %e, "queueing the undelivered follow-up");
            Err(failure)
        }
    }
}

/// Holds the follow-up's spawn as a `queued` session the machine's inbox lane
/// launches once its daemon is back. The op points at the row before the lane
/// can deliver it.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn queue<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    op: &Op,
    target: crate::routes::spawn::QueueTarget,
    req: &cctui_proto::api::SpawnRequest,
    raw: &[crate::uploads::RawUpload],
) -> Result<Op, AppError> {
    let queued_id = crate::routes::spawn::store_spawn_row(
        state,
        req,
        target.machine_uuid,
        raw,
        crate::store::sessions::SessionRowStatus::Queued,
    )
    .await?;
    let queued: Op = sqlx::query_as(concat!(
        "UPDATE session_followup_ops SET state = 'queued', queued_session_id = $2, \
             updated_at = now() \
         WHERE id = $1 RETURNING ",
        op_columns!()
    ))
    .bind(op.id)
    .bind(queued_id.to_string())
    .fetch_one(state.pool())
    .await?;
    if let Err(e) = crate::routes::spawn::enqueue_spawn(state, ctx, target, req, queued_id).await {
        sqlx::query("DELETE FROM sessions WHERE id = $1 AND status = 'queued'")
            .bind(queued_id.to_string())
            .execute(state.pool())
            .await?;
        return Err(e);
    }
    Ok(queued)
}

fn validated_key(raw: &str) -> Result<&str, AppError> {
    let key = raw.trim();
    if key.is_empty() || key.len() > IDEMPOTENCY_KEY_MAX {
        return Err(AppError::bad_request(format!(
            "idempotency_key must be 1 to {IDEMPOTENCY_KEY_MAX} characters"
        )));
    }
    Ok(key)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn start<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    source: &str,
    req: &FollowupRequest,
) -> Result<(StatusCode, FollowupResponse), AppError> {
    let key = validated_key(&req.idempotency_key)?;
    let new = NewOp {
        source,
        owner: crate::authz::session_owner(source, state.pool()).await?,
        key,
        reason: req.reason,
        instruction: req.instruction.trim(),
        archive_source: req.archive_source,
        command_id: Uuid::new_v4(),
    };
    let op = match begin(state.pool(), &new).await? {
        Begun::Started(op) => op,
        Begun::Existing(op) => return Ok((StatusCode::OK, op.response())),
        Begun::Busy(op) => return Ok((StatusCode::CONFLICT, op.response())),
        Begun::NoSource => return Err(AppError::not_found("session not found")),
    };
    match launch(state, ctx, &op).await {
        Ok(Launch::Spawned(spawned)) => {
            launched(state, op.id, &spawned).await?;
            let mut response = op.response();
            response.to = spawned.session_id.map(|s| s.to_string());
            Ok((StatusCode::ACCEPTED, response))
        }
        Ok(Launch::Awaiting(session)) => {
            watch(state, op.id);
            let mut response = op.response();
            response.to = session;
            Ok((StatusCode::ACCEPTED, response))
        }
        Ok(Launch::Queued(queued)) => Ok((StatusCode::ACCEPTED, queued.response())),
        Err(failure) => {
            let (code, Json(e)) = failure.response;
            fail(state, op.id, &e.error).await?;
            Err(AppError::new(code, e.error))
        }
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(source): Path<String>,
    Json(req): Json<FollowupRequest>,
) -> Result<Response, AppError> {
    let mode = chosen_mode::given(state.pool(), &source).await?;
    crate::routes::spawn::refuse_wider(kind.as_deref(), &ctx, mode)?;
    let (code, body) = start(&state, &ctx, &source, &req).await?;
    Ok((code, Json(body)).into_response())
}

#[cfg(test)]
#[path = "followup_op_tests.rs"]
mod tests;
