use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use cctui_server_kernel::store::{chosen_mode, client_purge};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use cctui_proto::adapter::{PermissionMode, RemoveInitiator, SessionChild};
use cctui_proto::api::{
    BatchArchiveResponse, Label, MessageRequest, RegisterRequest, RegisterResponse, RenameRequest,
    SessionListItem, SessionListResponse, SessionParentStub, SessionResult, SpawnRequest,
    SpawnResponse,
};
use cctui_proto::classifier::{Bucket, ClassifyInput, PrStatus, PrStatusCache, classify};
use cctui_proto::features::Feature;
use cctui_proto::models::{Attention, Liveness, Session, SessionEndReason, SessionStatus};
pub use cctui_server_kernel::sessions_types::{
    ArchiveOutcome, ConversationOrder, ConversationQuery, RenderableRow, bucket_from_signals,
};

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use crate::events::{self, Actor, Event, kind};
use crate::followup::{followup_count_sql, nests_under_parent, next_session_sql};
use crate::live_sessions::live_sessions_predicate;
use crate::preset_runs::StartedBy;
use crate::store::sessions::SessionRowStatus;

pub use cctui_proto::api::session_bindings::{SessionBinding, SwitchOption};

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn register<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<RegisterResponse>, AppError> {
    let Some(machine_uuid) = ctx.machine_id else {
        return Err(AppError::forbidden("a machine key is required"));
    };
    // Use Claude's session_id directly — it's our primary key now
    let session_id = req.claude_session_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let now = Utc::now();
    let session = Session {
        id: session_id.clone(),
        parent_id: req.parent_session_id,
        account_id: None,
        machine_id: req.machine_id,
        working_dir: req.working_dir,
        status: SessionStatus::New,
        registered_at: now,
        last_heartbeat: now,
        metadata: req.metadata.unwrap_or_else(|| serde_json::json!({})),
        adapter_id: None,
    };

    // A fresh registration is `new` — it becomes `active` on the first
    // transcript line / turn. Re-registration of an already-known session
    // (e.g. Claude restart) is treated the same way: status=new, let the
    // first activity promote it. Only a row of this user on this machine is
    // updated; anything else, including a row with no owner, is left alone.
    let Some(inserted) = crate::store::sessions::upsert_registered(
        state.pool(),
        &session,
        machine_uuid,
        ctx.user_id,
    )
    .await?
    else {
        return Err(AppError::not_found("session not found"));
    };
    if inserted {
        events::record(
            &state,
            Event::new(kind::SESSION_CREATED, Actor::Daemon)
                .session(&session_id)
                .machine(machine_uuid)
                .user(ctx.user_id)
                .detail(serde_json::json!({ "origin": "daemon-registered" })),
        );
    }

    let ws_url = format!(
        "{}/api/v1/stream/{}",
        state
            .config()
            .external_url
            .replacen("http://", "ws://", 1)
            .replacen("https://", "wss://", 1),
        session_id
    );
    {
        let mut registry = state.registry().write().await;
        registry.register(session.clone());
    }
    // Create (or reuse, on re-registration) the session's live stream channel
    // in the bus — delivery moved out of the registry handle.
    state.bus().register_session_stream(&session_id);

    tracing::info!(session_id = %session_id, machine = %session.machine_id, "session registered");
    Ok(Json(RegisterResponse { session_id, ws_url }))
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn deregister<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    // The session stays in DB as `inactive`, or archived if it was, and a
    // future turn/message can revive it.
    crate::store::sessions::set_inactive(state.pool(), &session_id, false).await?;
    {
        let mut registry = state.registry().write().await;
        registry.deregister(&session_id);
    }
    crate::guard_step::forget(&session_id);
    state.bus().deregister_session_stream(&session_id);
    tracing::info!(session_id = %session_id, "session deregistered");
    Ok(StatusCode::NO_CONTENT)
}

// Per-session ownership is enforced by the `Resource(Session, …)` guard in
// `authz.rs`: the single-object session routes declare that policy and the
// `enforce_route` middleware resolves owner via `machine_uuid -> machines.user_id`
// before the handler runs (404 unknown / 403 cross-user / admin bypass). The
// batch routes below still filter inline (`filter_owned_ids`) because a yes/no
// guard can't express "act only on the ids you own".

/// Resolve the owning user for a batch of session ids in one query, then keep
/// only the ids the caller may act on (admins keep every requested id). Used by
/// the batch archive/pin routes so a caller can't sweep other users' sessions.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn filter_owned_ids<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    if ctx.is_admin() {
        return Ok(ids.to_vec());
    }
    crate::store::sessions::visible_session_ids(state.pool(), ids, ctx.user_id).await
}

/// Derived-status thresholds. A session is considered:
/// - `Active` if its last heartbeat is within this window;
/// - `New` if it isn't active but was registered within this window;
/// - `Inactive` otherwise.
const STATUS_WINDOW_SECS: i64 = 5 * 60;

/// Liveness-dot thresholds (heartbeat age). `Active` (green) within the
/// active window, `Stale` (orange) up to the dead window, `Dead` (no dot)
/// beyond it.
pub use cctui_server_kernel::accounts_types::LIVENESS_ACTIVE_SECS;
pub const LIVENESS_DEAD_SECS: i64 = 60 * 60;

/// Query params for `GET /sessions`. Archived sessions are hidden unless
/// `?include_archived=true`. An older client's `show_hidden` is ignored.
#[derive(Debug, Default, Deserialize)]
pub struct ListParams {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(sqlx::FromRow)]
pub struct DbSession {
    pub id: String,
    parent_id: Option<String>,
    machine_id: String,
    working_dir: String,
    status: String,
    registered_at: DateTime<Utc>,
    last_heartbeat: DateTime<Utc>,
    metadata: serde_json::Value,
    adapter_id: Option<String>,
    resolved_machine_name: Option<String>,
    resolved_machine_hue: Option<i16>,
    resolved_machine_kind: Option<String>,
    room_id: Option<uuid::Uuid>,
    room_name: Option<String>,
    archived_at: Option<DateTime<Utc>>,
}

#[must_use]
pub fn derive_status(registered_at: DateTime<Utc>, last_heartbeat: DateTime<Utc>) -> SessionStatus {
    let now = Utc::now();
    if (now - last_heartbeat).num_seconds() < STATUS_WINDOW_SECS {
        SessionStatus::Active
    } else if (now - registered_at).num_seconds() < STATUS_WINDOW_SECS {
        SessionStatus::New
    } else {
        SessionStatus::Inactive
    }
}

/// Map heartbeat age onto the three-tier liveness dot.
#[must_use]
pub fn derive_liveness(last_heartbeat: DateTime<Utc>) -> Liveness {
    let age = (Utc::now() - last_heartbeat).num_seconds();
    if age < LIVENESS_ACTIVE_SECS {
        Liveness::Active
    } else if age < LIVENESS_DEAD_SECS {
        Liveness::Stale
    } else {
        Liveness::Dead
    }
}

/// Resolve the row's status + liveness, honouring sticky terminal states.
#[must_use]
pub fn resolve_status_liveness(
    row_status: &str,
    registered_at: DateTime<Utc>,
    last_heartbeat: DateTime<Utc>,
) -> (SessionStatus, Liveness) {
    let sticky = SessionRowStatus::parse(row_status).filter(|s| s.is_sticky());
    sticky.map_or_else(
        || (derive_status(registered_at, last_heartbeat), derive_liveness(last_heartbeat)),
        |s| {
            // Archived keeps its real liveness dot; ended/failed/draft → Dead.
            let liveness = if s == SessionRowStatus::Archived {
                derive_liveness(last_heartbeat)
            } else {
                Liveness::Dead
            };
            (s.to_wire(), liveness)
        },
    )
}

/// The bucket a listed row shows under: an ended row is Completed.
fn listed_bucket(
    row: &SignalRow,
    children: &[SessionChild],
    pr_cache: &HashMap<String, PrStatus<'_>>,
) -> Bucket {
    let input = ClassifyInput {
        tempo: row.tempo.as_deref(),
        state: row.agent_state.as_deref(),
        activity: row.activity.as_deref(),
        children,
        q: None,
        soft_limit_blocked: row.soft_limit_reason.as_deref(),
        ended: row.ended_at.is_some() || matches!(row.status.as_str(), "ended" | "failed"),
    };
    classify(&input, pr_cache)
}

/// The attention glyph is just the `Blocked` bucket surfaced as ✋ needs input.
#[must_use]
pub const fn attention_from_bucket(bucket: Bucket) -> Option<Attention> {
    match bucket {
        Bucket::Blocked => Some(Attention::NeedsInput),
        _ => None,
    }
}

/// Newest `message` event per listed session that is not a turn annotation or
/// a system marker (queue operations included): those never preview a row.
/// Codex notices stored before the daemon tagged them `system_marker` carry no
/// role, so they are excluded by their `codexNotice` type.
///
/// `event_type = 'message'` must stay character-identical to the predicate of
/// `idx_stream_events_latest_message` (migration 118). The role filter rides
/// on top as a residual, so the backward walk only steps past the few
/// bookkeeping rows that trail a turn. The per-session `LIMIT 1` is the other
/// half: any shape that groups or sorts the whole fan-out instead reads every
/// message row of every listed session.
///
/// Ships a prefix of the string `text` (else `content`) plus whether it was
/// cut; never the payload. The prefix is 400 chars, twice what
/// [`normalize_last_message`] keeps, or 64 KiB when the body opens on a tag, so
/// the wrappers cctui puts ahead of the prose close inside it.
const LAST_MESSAGE_SQL: &str = "SELECT s.session_id, left(e.body, c.n), length(e.body) > c.n, \
            e.created_at \
     FROM unnest($1::text[]) AS s(session_id) \
     JOIN LATERAL ( \
         SELECT COALESCE( \
                    CASE jsonb_typeof(se.payload->'text') \
                        WHEN 'string' THEN se.payload->>'text' END, \
                    CASE jsonb_typeof(se.payload->'content') \
                        WHEN 'string' THEN se.payload->>'content' END) AS body, \
                se.created_at \
         FROM stream_events se \
         WHERE se.session_id = s.session_id AND se.event_type = 'message' \
           AND COALESCE(se.payload->>'role', '') NOT IN ('turn_annotation', 'system_marker') \
           AND se.payload->>'type' IS DISTINCT FROM 'codexNotice' \
         ORDER BY se.created_at DESC \
         LIMIT 1 \
     ) e ON true \
     CROSS JOIN LATERAL ( \
         SELECT CASE WHEN e.body ~ '^\\s*<' THEN 65536 ELSE 400 END AS n \
     ) c";

/// Per-(session, model) token totals, maintained by a trigger on
/// `session_token_usage` (migration 132). `model` is stored as '' for NULL.
const SESSION_TOTALS_SQL: &str = "SELECT session_id, NULLIF(model, ''), \
            input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens \
     FROM session_usage_totals WHERE session_id = ANY($1)";

/// A turn's closing reply: non-empty, non-meta assistant text. Must stay the
/// predicate of `idx_stream_events_unread_reply`.
macro_rules! unread_reply {
    () => {
        "se.event_type = 'message' \
         AND se.payload->>'role' = 'assistant' \
         AND (se.payload->'meta') IS DISTINCT FROM 'true'::jsonb \
         AND btrim(COALESCE(se.payload->>'text', se.payload->>'content', '')) <> ''"
    };
}

/// What ends a turn after a reply: a user line or the `turn_duration`
/// annotation. Must stay the predicate of `idx_stream_events_unread_boundary`.
macro_rules! unread_boundary {
    () => {
        "se.event_type = 'message' \
         AND (se.payload->>'role' = 'user' \
              OR (se.payload->>'role' = 'turn_annotation' \
                  AND se.payload->>'annotation' = 'turn_duration'))"
    };
}

/// Unread = completed turns over `k(created_at, id, reply)`, the newest 400
/// replies and boundaries past the viewer's `last_seen_at`: a reply counts when
/// a boundary follows it, or when it is the newest and the agent is not
/// mid-turn. The 400-row window bounds a never-read session.
macro_rules! unread_count_sql {
    ($turn_rows:expr) => {
        concat!(
            "SELECT s.session_id, u.n \
             FROM unnest($1::text[]) AS s(session_id) \
             LEFT JOIN session_reads sr ON sr.session_id = s.session_id AND sr.user_id = $2 \
             LEFT JOIN sessions ss ON ss.id = s.session_id \
             CROSS JOIN LATERAL ( \
                 SELECT COUNT(*) FILTER (WHERE w.reply AND (NOT w.newer_reply \
                            OR (w.newer_reply IS NULL \
                                AND COALESCE(ss.agent_state, '') NOT IN ('working', 'running')))) AS n \
                 FROM ( \
                     SELECT k.reply, \
                            lag(k.reply) OVER (ORDER BY k.created_at DESC, k.id DESC) AS newer_reply \
                     FROM (",
            $turn_rows,
            ") k \
                 ) w \
             ) u"
        )
    };
}

/// The unread count before the turn indexes exist: one walk of
/// `idx_stream_events_latest_message`, reading each row's payload.
const UNREAD_COUNT_SQL: &str = unread_count_sql!(concat!(
    "SELECT se.created_at, se.id, se.payload->>'role' = 'assistant' AS reply \
     FROM stream_events se \
     WHERE se.session_id = s.session_id \
       AND se.created_at > COALESCE(sr.last_seen_at, '-infinity') \
       AND ((",
    unread_reply!(),
    ") OR (",
    unread_boundary!(),
    ")) ORDER BY se.created_at DESC, se.id DESC LIMIT 400"
));

/// The unread count once the turn indexes are valid: two index-only walks,
/// merged, that never read a payload.
const UNREAD_COUNT_INDEXED_SQL: &str = unread_count_sql!(concat!(
    "(SELECT se.created_at, se.id, true AS reply \
      FROM stream_events se \
      WHERE se.session_id = s.session_id \
        AND se.created_at > COALESCE(sr.last_seen_at, '-infinity') AND ",
    unread_reply!(),
    " ORDER BY se.created_at DESC, se.id DESC LIMIT 400) \
     UNION ALL \
     (SELECT se.created_at, se.id, false \
      FROM stream_events se \
      WHERE se.session_id = s.session_id \
        AND se.created_at > COALESCE(sr.last_seen_at, '-infinity') AND ",
    unread_boundary!(),
    " ORDER BY se.created_at DESC, se.id DESC LIMIT 400) \
     ORDER BY created_at DESC, id DESC LIMIT 400"
));

/// The two newest usage rows per listed session, `rn` 1 = newest: one short
/// backwards walk of `(session_id, created_at DESC)` per session.
const LAST_TWO_TURNS_SQL: &str = "SELECT s.session_id, u.input_tokens, u.cache_read_tokens, \
            u.cache_creation_tokens, u.created_at, \
            row_number() OVER (PARTITION BY s.session_id ORDER BY u.created_at DESC) AS rn \
     FROM unnest($1::text[]) AS s(session_id) \
     JOIN LATERAL ( \
         SELECT stu.input_tokens, stu.cache_read_tokens, stu.cache_creation_tokens, \
                stu.created_at \
         FROM session_token_usage stu \
         WHERE stu.session_id = s.session_id \
         ORDER BY stu.created_at DESC \
         LIMIT 2 \
     ) u ON true \
     ORDER BY s.session_id, rn";

/// `(session_id, preview, cut, created_at)` from [`LAST_MESSAGE_SQL`].
type LastMessageRow = (String, Option<String>, Option<bool>, DateTime<Utc>);

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_sessions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    worker: Option<Extension<crate::auth::BoundSession>>,
    Query(params): Query<ListParams>,
    req_headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, AppError> {
    let owned_live = owned_live_ids(&state, &ctx).await?;
    let mut with_ts: Vec<(DateTime<Utc>, SessionListItem)> = {
        let registry = state.registry().read().await;
        registry
            .list()
            .into_iter()
            .filter(|handle| {
                owned_live.as_ref().is_none_or(|owned| owned.contains(&handle.session.id))
            })
            .map(|handle| (handle.session.registered_at, live_list_item(handle)))
            .collect()
    };

    // Historical inactive sessions from DB (not currently in the live registry).
    let live_ids: HashSet<String> = with_ts.iter().map(|(_, s)| s.id.clone()).collect();
    let rows = fetch_listed_rows(&state, ctx.owner_filter(), params.include_archived).await?;
    with_ts.extend(
        rows.into_iter()
            .filter(|row| !live_ids.contains(&row.id))
            .map(|row| (row.registered_at, db_list_item(row))),
    );
    screen_hidden(&state, &ctx, &mut with_ts).await?;
    if let Some(Extension(crate::auth::BoundSession(own))) = &worker {
        with_ts.retain(|(_, s)| s.id == *own);
    }

    let sessions = enrich_and_sort(&state, Some(ctx.user_id), with_ts).await?;
    Ok(crate::http_cache::json_with_etag(
        &req_headers,
        &SessionListResponse { sessions, ..Default::default() },
    ))
}

/// Drops the sessions of the users and machines the admin hides.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn screen_hidden<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    with_ts: &mut Vec<(DateTime<Utc>, SessionListItem)>,
) -> Result<(), AppError> {
    let Some(set) = crate::routes::hidden_owners::applying_to(state.pool(), ctx).await? else {
        return Ok(());
    };
    let ids: Vec<String> = with_ts.iter().map(|(_, s)| s.id.clone()).collect();
    let hidden = crate::routes::hidden_owners::hidden_session_ids(state.pool(), &set, &ids).await?;
    with_ts.retain(|(_, item)| !hidden.contains(&item.id));
    Ok(())
}

/// Which live registry entries the caller may see: `None` for admins (all of
/// them). The registry's `machine_id` is freeform (UUID or hostname), so
/// ownership can't be read off the handle directly — resolve it from the DB. A
/// live session with no resolvable owner is EXCLUDED for non-admins rather
/// than leaked.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn owned_live_ids<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
) -> Result<Option<HashSet<String>>, AppError> {
    if ctx.is_admin() {
        return Ok(None);
    }
    let live_ids: Vec<String> = {
        let registry = state.registry().read().await;
        registry.list().into_iter().map(|h| h.session.id.clone()).collect()
    };
    let owned =
        crate::store::sessions::visible_session_ids(state.pool(), &live_ids, ctx.user_id).await?;
    Ok(Some(owned.into_iter().collect()))
}

/// Session rows for the list, scoped to `uid` (NULL for admin) via
/// `$1`, by the rule that opens a session. ALL non-archived sessions are always
/// returned (no cap) so live/working sessions are never silently truncated.
/// The LIMIT 25 cap applies only to the archived tail, and only when archived
/// history is requested (the webui paginates the archive list separately).
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_listed_rows<S: SessionsContext>(
    state: &S,
    uid: Option<uuid::Uuid>,
    include_archived: bool,
) -> Result<Vec<DbSession>, AppError> {
    let cols = "s.id, s.parent_id, s.machine_id, s.working_dir, s.status, \
                s.registered_at, s.last_heartbeat, s.metadata, s.adapter_id, \
                COALESCE(m.display_name, m.name) AS resolved_machine_name, \
                m.hue AS resolved_machine_hue, m.kind AS resolved_machine_kind, \
                s.room_id, rm.name AS room_name, s.archived_at";
    let agrees = crate::store::sessions::OWNER_AGREES;
    // Archived rooms are joined too: archiving a room archives its sessions, and
    // they keep their room so the archived view still groups by it.
    let non_archived_query = format!(
        "SELECT {cols} \
         FROM sessions s \
         LEFT JOIN machines m ON m.id = s.machine_uuid \
         LEFT JOIN rooms rm ON rm.id = s.room_id \
         WHERE {} \
         AND ($1::uuid IS NULL OR (m.user_id = $1 AND {agrees})) \
         ORDER BY s.registered_at DESC",
        live_sessions_predicate!("s"),
    );
    let mut rows: Vec<DbSession> = sqlx::query_as(sqlx::AssertSqlSafe(non_archived_query))
        .bind(uid)
        .fetch_all(state.pool())
        .await?;
    if include_archived {
        let archived_query = format!(
            "SELECT {cols} \
             FROM sessions s \
             LEFT JOIN machines m ON m.id = s.machine_uuid \
             LEFT JOIN rooms rm ON rm.id = s.room_id \
             WHERE s.status = 'archived' \
             AND ($1::uuid IS NULL OR (m.user_id = $1 AND {agrees})) \
             ORDER BY s.registered_at DESC LIMIT 25",
        );
        let archived: Vec<DbSession> = sqlx::query_as(sqlx::AssertSqlSafe(archived_query))
            .bind(uid)
            .fetch_all(state.pool())
            .await?;
        rows.extend(archived);
    }
    Ok(rows)
}

/// A list item with only the identity, status and machine columns filled in;
/// everything else waits for [`enrich`].
#[allow(clippy::too_many_arguments)]
fn skeleton_list_item(
    id: String,
    parent_id: Option<String>,
    machine_id: String,
    working_dir: String,
    status: SessionStatus,
    liveness: Liveness,
    registered_at: DateTime<Utc>,
    last_heartbeat: DateTime<Utc>,
    metadata: serde_json::Value,
    adapter_id: Option<cctui_proto::adapter::AdapterId>,
) -> SessionListItem {
    SessionListItem {
        id,
        parent_id,
        machine_id,
        working_dir,
        status,
        liveness,
        attention: None,
        bucket: Bucket::Working,
        token_usage: cctui_proto::models::TokenUsage::default(),
        origin: cctui_proto::api::SessionOrigin::from_metadata(&metadata),
        metadata,
        adapter_id,
        machine_name: None,
        machine_hue: None,
        machine_kind: None,
        last_message_text: None,
        last_message_at: None,
        registered_at: Some(registered_at),
        name: None,
        model: None,
        effort: None,
        permission_mode: None,
        mode_to_give: None,
        auto_approve: false,
        match_snippet: None,
        match_seq: None,
        last_activity_at: None,
        cache_cold: false,
        estimated_burst_tokens: None,
        hibernated: false,
        pinned: false,
        labels: Vec::new(),
        room_id: None,
        room_name: None,
        last_heartbeat: Some(last_heartbeat),
        account_name: None,
        unread_count: 0,
        activity_detail: None,
        last_tool_at: None,
        last_tool_name: None,
        tool_use_count: 0,
        todos: Vec::new(),
        user_actions: None,
        latest_outcome: None,
        context_counts: None,
        has_token_credentials: false,
        account_traffic_observed: false,
        pr_links: Vec::new(),
        end_reason: None,
        end_detail: None,
        ended_at: None,
        auto_archive_at: None,
        archived_by: None,
        archived_at: None,
        archive_when_done: false,
        keepalive: None,
        last_keepalive_at: None,
        launch_at: None,
        launch_error: None,
        next_session_id: None,
        followup_count: 0,
        tool_guard_bypass: false,
        hidden: false,
        context_tokens: None,
        context_window: None,
        auto_followup_at: None,
        auto_followup_held: None,
        auto_followup_override: None,
        voice_override: None,
        answers_children: false,
        guard_stuck: None,
    }
}

/// A live registry entry: time-derived status, the registry's running token
/// usage, no machine label yet.
fn live_list_item(handle: &crate::registry::SessionHandle) -> SessionListItem {
    let session = &handle.session;
    let mut item = skeleton_list_item(
        session.id.clone(),
        session.parent_id.clone(),
        session.machine_id.clone(),
        session.working_dir.clone(),
        derive_status(session.registered_at, session.last_heartbeat),
        derive_liveness(session.last_heartbeat),
        session.registered_at,
        session.last_heartbeat,
        session.metadata.clone(),
        session.adapter_id.clone(),
    );
    item.token_usage = handle.token_usage.clone();
    item.guard_stuck = crate::guard_step::stuck_on(&item.id);
    item
}

/// A historical DB row: sticky terminal states (archived/ended/failed) are NOT
/// re-derived from heartbeat, everything else is time-based; the machine label
/// comes from the row's join.
fn db_list_item(row: DbSession) -> SessionListItem {
    let (status, liveness) =
        resolve_status_liveness(&row.status, row.registered_at, row.last_heartbeat);
    let mut item = skeleton_list_item(
        row.id,
        row.parent_id,
        row.machine_id,
        row.working_dir,
        status,
        liveness,
        row.registered_at,
        row.last_heartbeat,
        row.metadata,
        row.adapter_id.map(cctui_proto::adapter::AdapterId::new),
    );
    item.machine_name = row.resolved_machine_name;
    item.machine_hue = row.resolved_machine_hue;
    item.machine_kind = row.resolved_machine_kind;
    item.room_id = row.room_id.map(|id| id.to_string());
    item.room_name = row.room_name;
    item.archived_at = row.archived_at;
    item
}

/// Cap a raw unread `COUNT(*)` to the badge's display ceiling (99). Negative or
/// overflowing DB values clamp into `0..=99`.
#[must_use]
pub fn cap_unread(n: i64) -> u32 {
    n.clamp(0, 99) as u32
}

/// The model catalog each session's usage is priced against, from the provider
/// row its newest session token binds to. Ungatewayed sessions are absent.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn session_catalogs<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> std::collections::HashMap<String, serde_json::Value> {
    sqlx::query_as::<_, (String, Option<serde_json::Value>)>(
        "SELECT DISTINCT ON (st.session_id) st.session_id, ap.models \
         FROM session_tokens st JOIN account_providers ap ON ap.id = st.account_id \
         WHERE st.session_id = ANY($1) \
         ORDER BY st.session_id, st.created_at DESC",
    )
    .bind(session_ids)
    .fetch_all(state.pool())
    .await
    .unwrap_or_else(|e| {
        tracing::warn!("db error (session catalogs): {e}");
        Vec::new()
    })
    .into_iter()
    .filter_map(|(sid, models)| Some((sid, models?)))
    .collect()
}

/// Shared enrichment for both the sessions list and search: resolve machine
/// names, aggregate token usage, attach last-message text, apply classifier
/// signals + display metadata + the in-memory auto-approve flag, then sort
/// most-recent-first. Returns the finished items ready to serialize.
#[tracing::instrument(target = "otel", skip_all)]
async fn enrich_and_sort<S: SessionsContext>(
    state: &S,
    viewer: Option<uuid::Uuid>,
    with_ts: Vec<(DateTime<Utc>, SessionListItem)>,
) -> Result<Vec<SessionListItem>, AppError> {
    let ctx = EnrichContext::fetch(state, viewer, &with_ts).await?;
    Ok(sort_sessions(enrich(with_ts, ctx)))
}

/// A machine's resolved label: `display_name` (operator override) over
/// `name`, plus its hue and kind.
type MachineLabel = (String, Option<i16>, String);

/// `(session_id, model, input, output, cache_read, cache_creation)` from
/// [`SESSION_TOTALS_SQL`].
type TokenTotalsRow = (String, Option<String>, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

/// Status signals + display metadata from the session row. A struct, not a
/// tuple: sqlx only implements `FromRow` for tuples up to 16 columns and this
/// select is past that.
#[derive(Debug, Default, sqlx::FromRow)]
#[allow(clippy::struct_excessive_bools)]
pub struct SignalRow {
    pub id: String,
    pub status: String,
    pub tempo: Option<String>,
    pub agent_state: Option<String>,
    pub activity: Option<String>,
    pub session_name: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub pinned: bool,
    pub soft_limit_reason: Option<String>,
    pub last_tool_at: Option<DateTime<Utc>>,
    pub last_tool_name: Option<String>,
    pub tool_use_count: i32,
    pub children: serde_json::Value,
    pub end_reason: Option<String>,
    pub end_detail: Option<String>,
    pub ended_at: Option<DateTime<Utc>>,
    pub permission_mode: Option<String>,
    pub chosen_mode: Option<String>,
    pub archived_by: Option<String>,
    pub archived_at: Option<DateTime<Utc>>,
    pub archive_when_done: bool,
    /// See [`crate::auto_archive::still_to_come`].
    pub still_to_come: bool,
    pub keepalive_json: Option<serde_json::Value>,
    pub last_keepalive_at: Option<DateTime<Utc>>,
    pub next_session_id: Option<String>,
    pub followup_count: i32,
    pub tool_guard_bypass: bool,
}

const SIGNAL_SQL: &str = concat!(
    "SELECT id, status, tempo, agent_state, activity, session_name, model, effort, pinned, \
            soft_limit_reason, last_tool_at, last_tool_name, tool_use_count, \
            children, end_reason, end_detail, ended_at, permission_mode, archived_by, \
            archived_at, keepalive_json, last_keepalive_at, \
            COALESCE(metadata->>'auto_archive' = 'true', false) AS archive_when_done, \
            tool_guard_bypass_by IS NOT NULL AS tool_guard_bypass, ",
    crate::auto_archive::still_to_come_sql!(),
    " AS still_to_come, ",
    cctui_server_kernel::chosen_mode_sql!("sessions"),
    " AS chosen_mode, ",
    next_session_sql!(),
    " AS next_session_id, ",
    followup_count_sql!(),
    " AS followup_count \
     FROM sessions WHERE id = ANY($1)"
);

/// Everything [`enrich`] merges into the listed items, keyed by session id
/// (machines by `machines.id` or `machines.name`), fetched up front so the
/// merge itself is pure.
///
/// Sessions absent from a map keep the item's default.
#[derive(Debug, Default)]
pub struct EnrichContext {
    machines: HashMap<String, MachineLabel>,
    token_usage: HashMap<String, cctui_proto::models::TokenUsage>,
    last_messages: HashMap<String, (Option<String>, DateTime<Utc>)>,
    /// `None` when there is no viewer to count unread messages for.
    unread: Option<HashMap<String, u32>>,
    todos: HashMap<String, serde_json::Value>,
    user_actions: HashMap<String, cctui_proto::api::UserActionCounts>,
    latest_outcomes: HashMap<String, cctui_proto::api::outcome::SessionOutcome>,
    context_counts: HashMap<String, cctui_proto::api::ContextCounts>,
    preset_runs: HashMap<String, serde_json::Value>,
    auto_blocks: HashMap<String, usize>,
    pub signals: HashMap<String, SignalRow>,
    pr_snapshot: HashMap<String, cctui_proto::classifier::OwnedPrStatus>,
    labels: HashMap<String, Vec<Label>>,
    account_names: HashMap<String, String>,
    with_credentials: HashSet<String>,
    traffic_observed: HashSet<String>,
    /// Those that run and ask the user something.
    asking: HashSet<String>,
    auto_approve: HashSet<String>,
    last_turns: HashMap<String, LastTurn>,
    auto_followup: HashMap<String, crate::auto_followup::Prefs>,
    voices: HashMap<String, cctui_proto::voice::VoiceOverride>,
    answer_children: HashSet<String>,
    automation: bool,
    /// Queued draft launches: `(launch_at, last_error)` by draft id.
    scheduled_launches: HashMap<String, (DateTime<Utc>, Option<String>)>,
    archive_after_secs: u64,
}

impl EnrichContext {
    /// One batched query per signal over the listed sessions, in three
    /// concurrent lanes so a page holds at most three pool connections; nothing
    /// is queried for an empty list.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn fetch<S: SessionsContext>(
        state: &S,
        viewer: Option<uuid::Uuid>,
        with_ts: &[(DateTime<Utc>, SessionListItem)],
    ) -> Result<Self, AppError> {
        let session_ids: Vec<String> = with_ts.iter().map(|(_, s)| s.id.clone()).collect();
        if session_ids.is_empty() {
            return Ok(Self {
                archive_after_secs: state.config().archive_after_secs,
                ..Self::default()
            });
        }
        let (people, transcript, rows) = tokio::try_join!(
            Self::fetch_people(state, viewer, with_ts, &session_ids),
            Self::fetch_transcript(state, &session_ids),
            Self::fetch_rows(state, &session_ids),
        )?;
        Ok(Self {
            machines: people.machines,
            unread: people.unread,
            user_actions: people.user_actions,
            auto_followup: people.auto_followup,
            voices: people.voices,
            answer_children: people.answer_children,
            auto_approve: people.auto_approve,
            scheduled_launches: people.scheduled_launches,
            token_usage: transcript.token_usage,
            last_messages: transcript.last_messages,
            last_turns: transcript.last_turns,
            pr_snapshot: state.pr_status_cache().snapshot(),
            automation: state.config().features.contains(Feature::Automation),
            archive_after_secs: state.config().archive_after_secs,
            ..rows
        })
    }

    /// Machines, the viewer's unread counts, open user actions, follow-up
    /// preferences, auto-approve and queued draft launches.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn fetch_people<S: SessionsContext>(
        state: &S,
        viewer: Option<uuid::Uuid>,
        with_ts: &[(DateTime<Utc>, SessionListItem)],
        session_ids: &[String],
    ) -> Result<Self, AppError> {
        let machine_ids: Vec<String> = with_ts
            .iter()
            .map(|(_, s)| s.machine_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let mut ctx =
            Self { machines: fetch_machine_labels(state, &machine_ids).await?, ..Self::default() };
        if let Some(uid) = viewer {
            ctx.unread = Some(fetch_unread_counts(state, session_ids, uid).await?);
        }
        ctx.user_actions = fetch_user_actions(state, session_ids).await?;
        ctx.auto_followup = crate::auto_followup::prefs_for(state.pool(), session_ids).await?;
        ctx.answer_children = crate::child_answers::granted(state.pool(), session_ids).await?;
        if state.config().features.contains(Feature::AutoApprove) {
            ctx.auto_approve =
                crate::session_overrides::auto_approving(state.pool(), session_ids).await?;
        }
        if state.config().features.contains(Feature::Voice) {
            ctx.voices = crate::session_voice::of_all(state.pool(), session_ids).await?;
        }
        let draft_ids: Vec<String> = with_ts
            .iter()
            .filter(|(_, s)| s.status == SessionStatus::Draft)
            .map(|(_, s)| s.id.clone())
            .collect();
        if !draft_ids.is_empty() && state.config().features.contains(Feature::Scheduling) {
            ctx.scheduled_launches =
                crate::scheduled_spawns::pending_for(state.pool(), &draft_ids).await?;
        }
        Ok(ctx)
    }

    /// Token usage, the last message and the last two turns.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn fetch_transcript<S: SessionsContext>(
        state: &S,
        session_ids: &[String],
    ) -> Result<Self, AppError> {
        Ok(Self {
            last_messages: fetch_last_messages(state, session_ids).await?,
            token_usage: fetch_token_usage(state, session_ids).await?,
            last_turns: fetch_last_turns(state, session_ids).await?,
            ..Self::default()
        })
    }

    /// Session-row signals, todos, outcomes, context, labels and accounts.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn fetch_rows<S: SessionsContext>(
        state: &S,
        session_ids: &[String],
    ) -> Result<Self, AppError> {
        Ok(Self {
            signals: fetch_signals(state, session_ids).await?,
            todos: fetch_todos(state, session_ids).await?,
            latest_outcomes: crate::outcome::latest_of(state.pool(), session_ids).await?,
            context_counts: fetch_context_counts(state.pool(), session_ids).await?,
            preset_runs: crate::preset_runs::of_sessions(state.pool(), session_ids).await?,
            auto_blocks: crate::auto_blocks::of_sessions(state.pool(), session_ids).await?,
            labels: fetch_labels(state, session_ids).await?,
            account_names: fetch_account_names(state, session_ids).await?,
            with_credentials: fetch_token_holders(state, session_ids).await?,
            traffic_observed: fetch_traffic_observed(state, session_ids).await?,
            asking: fetch_asking(state.pool(), session_ids).await?,
            ..Self::default()
        })
    }
}

/// `sessions.machine_id` is freeform: daemon-spawned sessions carry the
/// machine UUID, but legacy `/register` callers carry the OS hostname. Match
/// on either `id` or `name`; historical sessions for purged machines simply
/// stay unresolved.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_machine_labels<S: SessionsContext>(
    state: &S,
    machine_ids: &[String],
) -> Result<HashMap<String, MachineLabel>, AppError> {
    #[allow(clippy::type_complexity)]
    let rows: Vec<(String, String, Option<String>, Option<i16>, String)> = sqlx::query_as(
        "SELECT id::text, name, display_name, hue, kind FROM machines \
         WHERE id::text = ANY($1) OR name = ANY($1)",
    )
    .bind(machine_ids)
    .fetch_all(state.pool())
    .await?;
    let mut by_key: HashMap<String, MachineLabel> = HashMap::with_capacity(rows.len() * 2);
    for (id, name, display_name, hue, kind) in rows {
        let resolved = display_name.unwrap_or_else(|| name.clone());
        by_key.insert(id, (resolved.clone(), hue, kind.clone()));
        by_key.insert(name, (resolved, hue, kind));
    }
    Ok(by_key)
}

/// Token usage per session, from the running per-model totals the
/// `session_token_usage` trigger keeps, priced against each session's catalog.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_token_usage<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, cctui_proto::models::TokenUsage>, AppError> {
    let rows: Vec<TokenTotalsRow> =
        sqlx::query_as(SESSION_TOTALS_SQL).bind(session_ids).fetch_all(state.pool()).await?;
    let catalogs = session_catalogs(state, session_ids).await;
    Ok(fold_token_totals(rows, &catalogs))
}

/// Sum the per-model totals into one usage per session, pricing each model
/// row against the session's catalog. NULL counters read as 0.
fn fold_token_totals(
    rows: Vec<TokenTotalsRow>,
    catalogs: &HashMap<String, serde_json::Value>,
) -> HashMap<String, cctui_proto::models::TokenUsage> {
    let mut by_session: HashMap<String, cctui_proto::models::TokenUsage> = HashMap::new();
    for (sid, model, ti, to, cr, cc) in rows {
        let (input, cached_input, output, cache_creation) =
            (ti.unwrap_or(0), cr.unwrap_or(0), to.unwrap_or(0), cc.unwrap_or(0));
        let cost = crate::cost::tallies_cost_usd(
            catalogs.get(&sid),
            &[(
                model,
                crate::cost::TokenUsage::recorded(input, cache_creation, cached_input, output),
            )],
        );
        let to_u64 = |v: i64| u64::try_from(v).unwrap_or(0);
        let e = by_session.entry(sid).or_default();
        e.tokens_in += to_u64(input);
        e.tokens_out += to_u64(output);
        e.cache_read_tokens += to_u64(cached_input);
        e.cache_creation_tokens += to_u64(cache_creation);
        e.cost_usd += cost;
    }
    by_session
}

#[allow(clippy::type_complexity)]
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_last_messages<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, (Option<String>, DateTime<Utc>)>, AppError> {
    let rows: Vec<LastMessageRow> =
        sqlx::query_as(LAST_MESSAGE_SQL).bind(session_ids).fetch_all(state.pool()).await?;
    Ok(rows
        .into_iter()
        .map(|(sid, body, cut, ts)| {
            (sid, (body.map(|b| preview_last_message(&b, cut.unwrap_or(false))), ts))
        })
        .collect())
}

/// Unread counts for the viewer, past their `session_reads.last_seen_at`.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_unread_counts<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
    viewer: uuid::Uuid,
) -> Result<HashMap<String, u32>, AppError> {
    let sql = if unread_indexes_ready(state.pool()).await {
        UNREAD_COUNT_INDEXED_SQL
    } else {
        UNREAD_COUNT_SQL
    };
    let rows: Vec<(String, i64)> =
        sqlx::query_as(sql).bind(session_ids).bind(viewer).fetch_all(state.pool()).await?;
    Ok(rows.into_iter().map(|(sid, n)| (sid, cap_unread(n))).collect())
}

static UNREAD_INDEXES_READY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether both unread turn indexes are valid; remembered once they are.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn unread_indexes_ready(pool: &sqlx::PgPool) -> bool {
    use std::sync::atomic::Ordering;
    if UNREAD_INDEXES_READY.load(Ordering::Relaxed) {
        return true;
    }
    let ready = sqlx::query_scalar::<_, bool>(
        "SELECT count(*) = 2 FROM pg_index \
         WHERE indexrelid IN (to_regclass('public.idx_stream_events_unread_reply'), \
                              to_regclass('public.idx_stream_events_unread_boundary')) \
           AND indisvalid AND indisready",
    )
    .fetch_one(pool)
    .await
    .unwrap_or(false);
    UNREAD_INDEXES_READY.store(ready, Ordering::Relaxed);
    ready
}

/// Agent task lists. A separate round-trip rather than another [`SignalRow`]
/// column: that struct's select is already past sqlx's tuple ceiling.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_todos<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, serde_json::Value>, AppError> {
    let rows: Vec<(String, serde_json::Value)> =
        sqlx::query_as("SELECT id, todos FROM sessions WHERE id = ANY($1) AND todos IS NOT NULL")
            .bind(session_ids)
            .fetch_all(state.pool())
            .await?;
    Ok(rows.into_iter().collect())
}

/// Rules the latest launch delivered and memories held, per session; sessions
/// with neither are left out.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_context_counts(
    pool: &sqlx::PgPool,
    session_ids: &[String],
) -> Result<HashMap<String, cctui_proto::api::ContextCounts>, AppError> {
    let rows: Vec<(String, i32, i64)> = sqlx::query_as(
        "SELECT sc.spawn_key, jsonb_array_length(sc.rules), \
         (SELECT count(*) FROM context_items ci \
          WHERE ci.id = ANY(sc.item_ids) AND ci.kind = 'memory') \
         FROM session_context sc WHERE sc.spawn_key = ANY($1)",
    )
    .bind(session_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(sid, rules, memories)| {
            let counts = cctui_proto::api::ContextCounts {
                rules: u32::try_from(rules).unwrap_or(0),
                memories: u32::try_from(memories).unwrap_or(u32::MAX),
            };
            (counts.rules > 0 || counts.memories > 0).then_some((sid, counts))
        })
        .collect())
}

/// Open "needs you" counts, own and rolled up from the session's subagents: a
/// parent following a child has to see that the child is blocked on the user.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_user_actions<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, cctui_proto::api::UserActionCounts>, AppError> {
    type CountRow = (String, Option<String>, i64, i64);
    let rows: Vec<CountRow> = sqlx::query_as(concat!(
        "SELECT ua.session_id, CASE WHEN ",
        nests_under_parent!("s"),
        " THEN s.parent_id END AS parent, count(*), \
         count(*) FILTER (WHERE ua.blocking) \
         FROM session_user_actions ua JOIN sessions s ON s.id = ua.session_id \
         WHERE ua.status = 'open' AND (ua.session_id = ANY($1) OR s.parent_id = ANY($1)) \
         GROUP BY 1, 2",
    ))
    .bind(session_ids)
    .fetch_all(state.pool())
    .await?;
    let listed: HashSet<&String> = session_ids.iter().collect();
    let mut out: HashMap<String, cctui_proto::api::UserActionCounts> = HashMap::new();
    for (sid, parent_id, open, blocking) in &rows {
        let open = u32::try_from(*open).unwrap_or(u32::MAX);
        let blocking = u32::try_from(*blocking).unwrap_or(u32::MAX);
        if listed.contains(sid) {
            let entry = out.entry(sid.clone()).or_default();
            entry.open += open;
            entry.blocking += blocking;
        }
        if let Some(parent) = parent_id.as_ref().filter(|p| listed.contains(p)) {
            let entry = out.entry(parent.clone()).or_default();
            entry.child_open += open;
            entry.child_blocking += blocking;
        }
    }
    Ok(out)
}

#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_signals<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, SignalRow>, AppError> {
    let rows: Vec<SignalRow> =
        sqlx::query_as(SIGNAL_SQL).bind(session_ids).fetch_all(state.pool()).await?;
    Ok(rows.into_iter().map(|row| (row.id.clone(), row)).collect())
}

/// Session labels: one batched join over the junction table, bucketed per
/// session, name-sorted.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_labels<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, Vec<Label>>, AppError> {
    type LabelRow = (String, uuid::Uuid, String, String);
    let rows: Vec<LabelRow> = sqlx::query_as(
        "SELECT sl.session_id, l.id, l.name, l.color \
         FROM session_labels sl JOIN labels l ON l.id = sl.label_id \
         WHERE sl.session_id = ANY($1) \
         ORDER BY lower(l.name)",
    )
    .bind(session_ids)
    .fetch_all(state.pool())
    .await?;
    let mut by_session: HashMap<String, Vec<Label>> = HashMap::new();
    for (sid, id, name, color) in rows {
        by_session.entry(sid).or_default().push(Label { id: id.to_string(), name, color });
    }
    Ok(by_session)
}

/// Account each session runs under. `sessions.account_id` is unused legacy;
/// the real binding lives in `session_tokens` (minted at dispatch/gateway).
/// Resolve the most recent non-revoked token per session to its identity's
/// `accounts.name` (via `account_providers`). Absent for sessions that never
/// routed through the gateway (e.g. plain local sessions).
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_account_names<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, String>, AppError> {
    let rows: Vec<(String, String)> =
        sqlx::query_as(ACCOUNT_NAMES_SQL).bind(session_ids).fetch_all(state.pool()).await?;
    Ok(rows.into_iter().collect())
}

/// The account each session ran on: its live token's, else its newest revoked
/// one, so an ended session keeps its account.
const ACCOUNT_NAMES_SQL: &str = "SELECT DISTINCT ON (st.session_id) st.session_id, a.name \
     FROM session_tokens st \
     JOIN account_providers ap ON ap.id = st.account_id \
     JOIN accounts a ON a.id = ap.account_id \
     WHERE st.session_id = ANY($1) \
     ORDER BY st.session_id, (st.revoked_at IS NULL) DESC, st.created_at DESC";

/// Sessions holding live token↔account credentials. Independent of the
/// account-name join: a token whose `accounts` row was deleted (or that never
/// resolved a name) still counts. Present iff a non-revoked `session_tokens`
/// row with a present `encrypted_token` exists.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_token_holders<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashSet<String>, AppError> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT session_id FROM session_tokens \
         WHERE session_id = ANY($1) AND revoked_at IS NULL AND encrypted_token IS NOT NULL",
    )
    .bind(session_ids)
    .fetch_all(state.pool())
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Sessions with a token that was ever presented at the gateway
/// (`last_used_at` stamped), revoked or not: ending a session revokes its
/// tokens.
///
/// An account-bound session missing here was never routed through the
/// gateway — the webui's "no gateway traffic observed" warning.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn fetch_traffic_observed<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashSet<String>, AppError> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT DISTINCT session_id FROM session_tokens \
         WHERE session_id = ANY($1) AND last_used_at IS NOT NULL",
    )
    .bind(session_ids)
    .fetch_all(state.pool())
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// The harness need not say that it waits: opencode reports `working` and an ACP
/// agent `active` while a prompt is open, and no item shows in a status.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_asking(
    pool: &sqlx::PgPool,
    session_ids: &[String],
) -> Result<HashSet<String>, sqlx::Error> {
    let ids: Vec<String> = sqlx::query_scalar(concat!(
        "SELECT s.id FROM sessions s WHERE s.id = ANY($1) AND s.ended_at IS NULL \
           AND s.status NOT IN ('archived', 'ended', 'failed') AND ",
        crate::waiting::asks_user_sql!()
    ))
    .bind(session_ids)
    .fetch_all(pool)
    .await?;
    Ok(ids.into_iter().collect())
}

/// Cold-cache surfacing. The per-message cache split lives in
/// `session_token_usage`; the running totals flatten it, so the two most
/// recent rows per session derive `cache_cold`, `last_activity_at` (lets the
/// client predict cache expiry, Anthropic's ~5-min sliding window, before the
/// next send) and `estimated_burst_tokens`.
#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_last_turns<S: SessionsContext>(
    state: &S,
    session_ids: &[String],
) -> Result<HashMap<String, LastTurn>, AppError> {
    let rows: Vec<LastTurnRow> =
        sqlx::query_as(LAST_TWO_TURNS_SQL).bind(session_ids).fetch_all(state.pool()).await?;
    Ok(fold_last_turns(rows))
}

/// Merge the fetched context into the items. Pure: the only inputs are the
/// items and `ctx`.
#[must_use]
pub fn enrich(
    mut with_ts: Vec<(DateTime<Utc>, SessionListItem)>,
    mut ctx: EnrichContext,
) -> Vec<(DateTime<Utc>, SessionListItem)> {
    let pr_cache = PrStatusCache::borrow_map(&ctx.pr_snapshot);
    for (_, s) in &mut with_ts {
        if s.machine_name.is_none()
            && let Some((name, hue, kind)) = ctx.machines.get(&s.machine_id)
        {
            s.machine_name = Some(name.clone());
            s.machine_hue = *hue;
            s.machine_kind = Some(kind.clone());
        }
        if let Some(usage) = ctx.token_usage.remove(&s.id) {
            s.token_usage = usage;
        }
        if let Some((text, ts)) = ctx.last_messages.remove(&s.id) {
            s.last_message_text = text;
            s.last_message_at = Some(ts);
        }
        if let Some(unread) = ctx.unread.as_mut() {
            s.unread_count = unread.remove(&s.id).unwrap_or(0);
        }
        if let Some(v) = ctx.todos.remove(&s.id) {
            s.todos = serde_json::from_value(v).unwrap_or_default();
        }
        s.user_actions = ctx.user_actions.remove(&s.id);
        s.latest_outcome = ctx.latest_outcomes.remove(&s.id);
        s.context_counts = ctx.context_counts.remove(&s.id);
        if let Some(run) = ctx.preset_runs.remove(&s.id)
            && let Some(metadata) = s.metadata.as_object_mut()
        {
            metadata.insert(crate::preset_runs::METADATA_KEY.to_owned(), run);
        }
        if let Some(blocks) = ctx.auto_blocks.remove(&s.id)
            && let Some(metadata) = s.metadata.as_object_mut()
        {
            metadata.insert(crate::auto_blocks::METADATA_KEY.to_owned(), blocks.into());
        }
        let turn_hold = ctx.signals.remove(&s.id).and_then(|row| {
            let over = ctx.auto_followup.get(&s.id).and_then(|p| p.over.as_ref());
            let held = followup_hold(&row, over);
            apply_signals(s, row, &pr_cache, ctx.archive_after_secs);
            held
        });
        if ctx.asking.contains(&s.id) {
            s.bucket = Bucket::Blocked;
            s.attention = attention_from_bucket(s.bucket);
        }
        if let Some(labels) = ctx.labels.remove(&s.id) {
            s.labels = labels;
        }
        if let Some(name) = ctx.account_names.remove(&s.id) {
            s.account_name = Some(name);
        }
        s.has_token_credentials = ctx.with_credentials.contains(&s.id);
        s.account_traffic_observed = ctx.traffic_observed.contains(&s.id);
        s.auto_approve = ctx.auto_approve.contains(&s.id);
        if let Some((at, err)) = ctx.scheduled_launches.remove(&s.id) {
            s.launch_at = Some(at);
            s.launch_error = err;
        }
        if let Some(turn) = ctx.last_turns.remove(&s.id) {
            s.last_activity_at = Some(turn.at);
            s.cache_cold = turn.cache_cold();
            s.estimated_burst_tokens = turn.estimated_burst_tokens();
            s.context_tokens = turn.context_tokens();
        }
        s.voice_override = ctx.voices.remove(&s.id);
        s.answers_children = ctx.answer_children.contains(&s.id);
        let prefs = ctx.auto_followup.remove(&s.id);
        crate::auto_followup::fill(s, prefs, turn_hold, ctx.automation);
    }
    with_ts
}

/// The row's own turn state, without the PR attention a listed bucket adds.
fn followup_hold(
    row: &SignalRow,
    over: Option<&cctui_proto::api::auto_followup::AutoFollowupOverride>,
) -> Option<crate::auto_followup::Hold> {
    crate::auto_followup::hold(&crate::auto_followup::Signals {
        status: &row.status,
        ended: row.ended_at.is_some(),
        pinned: crate::auto_followup::pin_holds(row.pinned, over),
        child: false,
        tempo: row.tempo.as_deref(),
        agent_state: row.agent_state.as_deref(),
        activity: row.activity.as_deref(),
        soft_limit: row.soft_limit_reason.as_deref(),
    })
}

/// Apply the session row's status signals + display metadata: the bucket and
/// its ✋ attention glyph (from the classifier), name/model/effort, and the
/// end/archive/keepalive bookkeeping.
fn apply_signals(
    s: &mut SessionListItem,
    row: SignalRow,
    pr_cache: &HashMap<String, PrStatus<'_>>,
    archive_after_secs: u64,
) {
    let children: Vec<SessionChild> =
        serde_json::from_value(row.children.clone()).unwrap_or_default();
    let bucket = listed_bucket(&row, &children, pr_cache);
    s.end_reason = row.end_reason.as_deref().map(SessionEndReason::parse);
    s.end_detail = row.end_detail;
    s.ended_at = row.ended_at;
    s.pr_links = children.iter().filter(|c| c.kind == "pr").map(|c| c.href.clone()).collect();
    s.bucket = bucket;
    s.attention = attention_from_bucket(bucket);
    // Worker exited but resumable on reply. The adapter parks the marker in
    // `tempo`; the next live snapshot after a resume overwrites it.
    s.hibernated = row.tempo.as_deref() == Some("hibernated");
    s.name = row.session_name;
    s.model = row.model;
    s.effort = row.effort;
    s.mode_to_give =
        chosen_mode::to_give_elsewhere(row.chosen_mode.as_deref(), row.permission_mode.as_deref());
    s.permission_mode = row.permission_mode;
    s.pinned = row.pinned;
    s.archived_by = row.archived_by.as_deref().and_then(RemoveInitiator::parse);
    s.archived_at = row.archived_at;
    s.archive_when_done = row.archive_when_done && s.status != SessionStatus::Archived;
    s.auto_archive_at = crate::auto_archive::stale_archive_due(
        s.status,
        s.pinned,
        s.last_heartbeat,
        archive_after_secs,
    )
    .filter(|_| !row.still_to_come);
    s.keepalive = row.keepalive_json.and_then(|v| serde_json::from_value(v).ok());
    s.last_keepalive_at = row.last_keepalive_at;
    s.next_session_id = row.next_session_id;
    s.followup_count = u32::try_from(row.followup_count).unwrap_or(0);
    s.activity_detail = row.activity;
    s.last_tool_at = row.last_tool_at;
    s.last_tool_name = row.last_tool_name;
    s.tool_use_count = row.tool_use_count.clamp(0, i32::MAX) as u32;
    s.tool_guard_bypass = row.tool_guard_bypass;
}

/// `(session_id, input, cache_read, cache_creation, created_at, rn)` from
/// [`LAST_TWO_TURNS_SQL`].
pub type LastTurnRow = (String, i64, i64, i64, DateTime<Utc>, i64);

/// A session's newest usage row, plus the previous turn's context to judge
/// its cache behaviour against (0 when there was no previous turn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastTurn {
    input: i64,
    cache_read: i64,
    cache_creation: i64,
    at: DateTime<Utc>,
    prev_context: i64,
}

impl LastTurn {
    /// The turn re-billed a prefix it should have read back
    /// (`cache_read < 0.5 * previous context`). Without a previous turn only
    /// the crude `cache_creation > 0 && cache_read == 0` signal is available;
    /// that misses the common case, since tools+system always match, so
    /// `cache_read` is never actually 0.
    fn cache_cold(self) -> bool {
        if self.prev_context > 0 {
            (self.cache_read.max(0) as f64) < (self.prev_context as f64 * 0.5)
        } else {
            self.cache_creation > 0 && self.cache_read == 0
        }
    }

    /// Context size re-written to cache on the next send (≈ the full cached
    /// prefix from the last turn); `None` when nothing was cached.
    fn estimated_burst_tokens(self) -> Option<u64> {
        let burst = u64::try_from(self.cache_read.saturating_add(self.cache_creation)).unwrap_or(0);
        (burst > 0).then_some(burst)
    }

    /// The prompt the turn sent. Codex stores its cached share as `cache_read`
    /// and the rest as `input`, so this is the same quantity for both harnesses.
    #[must_use]
    pub fn context_tokens(self) -> Option<u64> {
        let sent = self.input.max(0) + self.cache_read.max(0) + self.cache_creation.max(0);
        u64::try_from(sent).ok().filter(|t| *t > 0)
    }
}

/// Fold [`LAST_TWO_TURNS_SQL`] rows (`rn` 1 = newest) into one [`LastTurn`]
/// per session. A `rn = 2` row without its `rn = 1` sibling is ignored.
#[must_use]
pub fn fold_last_turns(rows: Vec<LastTurnRow>) -> HashMap<String, LastTurn> {
    let mut by_session: HashMap<String, LastTurn> = HashMap::new();
    for (sid, input, cache_read, cache_creation, at, rn) in rows {
        match rn {
            1 => {
                by_session.entry(sid).or_insert(LastTurn {
                    input,
                    cache_read,
                    cache_creation,
                    at,
                    prev_context: 0,
                });
            }
            2 => {
                if let Some(entry) = by_session.get_mut(&sid) {
                    entry.prev_context = input.max(0) + cache_read.max(0) + cache_creation.max(0);
                }
            }
            _ => {}
        }
    }
    by_session
}

/// Pinned sessions sort above everything. Within each group, most recent
/// message first so active sessions float to the top; a session with no
/// messages yet falls back to its registration time.
fn sort_sessions(mut with_ts: Vec<(DateTime<Utc>, SessionListItem)>) -> Vec<SessionListItem> {
    with_ts.sort_by(|a, b| {
        let key = |s: &SessionListItem, reg: DateTime<Utc>| s.last_message_at.unwrap_or(reg);
        b.1.pinned.cmp(&a.1.pinned).then_with(|| key(&b.1, b.0).cmp(&key(&a.1, a.0)))
    });
    with_ts.into_iter().map(|(_, s)| s).collect()
}

/// Query params for `GET /sessions/search`.
///
/// Each free-text term of `q` is
/// folded like the rendered transcript and matched (case-insensitively,
/// trgm-accelerated) against a session's search chunks plus its
/// id/name/working-dir. `include_archived` sets the scope: `false` searches
/// live (non-archived) sessions only, `true` searches all. With an empty `q`
/// and `include_archived=true` this becomes "browse the archive" — archived
/// sessions, newest first. Pages follow the response's `next_cursor`; `offset`
/// is honoured only without one. `exclude_dispatched` drops unpinned sessions
/// of dispatch/ephemeral machines and the subagents nested under them.
#[derive(Debug, Default, Deserialize)]
pub struct SearchParams {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub include_archived: bool,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub cursor: Option<String>,
    #[serde(default)]
    pub exclude_dispatched: bool,
    /// `mine` leaves out what presets started, `scheduled` keeps only that.
    #[serde(default)]
    pub started_by: StartedBy,
}

/// Shared SELECT + machine-name and room joins: the full `DbSession`
/// projection. Every `query_as::<DbSession>` builds on it, so a new field
/// cannot be added to one query and forgotten in another.
pub const DB_SESSION_SELECT: &str = "SELECT s.id, s.parent_id, s.machine_id, s.working_dir, s.status, \
            s.registered_at, s.last_heartbeat, s.metadata, s.adapter_id, \
            COALESCE(m.display_name, m.name) AS resolved_machine_name, \
            m.hue AS resolved_machine_hue, m.kind AS resolved_machine_kind, \
            s.room_id, rm.name AS room_name, s.archived_at \
     FROM sessions s \
     LEFT JOIN machines m ON m.id = s.machine_uuid \
     LEFT JOIN rooms rm ON rm.id = s.room_id";

const SEARCH_DEFAULT_LIMIT: i64 = 100;
const SEARCH_MAX_LIMIT: i64 = 500;
/// Sessions tested per statement of the search scan.
const SEARCH_WINDOW: i64 = 200;
/// Past this the scan stops between windows and the page comes back partial.
pub const SEARCH_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
/// Caps any one search statement, so a single window cannot outlive the budget
/// by much.
const SEARCH_STATEMENT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
/// Newest matching chunks of a session ranked for its snippet.
const SNIPPET_CANDIDATES: i64 = 50;

/// Escape LIKE/ILIKE wildcards so a user's literal `%`/`_` aren't treated as
/// pattern metacharacters, then wrap in `%…%` for a substring match. `\` is
/// the default ILIKE escape char.
#[must_use]
pub fn ilike_contains(q: &str) -> String {
    let escaped = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{escaped}%")
}

const SMART_DOUBLE_QUOTES: &[char] = &['\u{201C}', '\u{201D}', '\u{201E}', '\u{201F}'];

/// Left alone once a straight `"` is present: smart quotes inside its phrases
/// are text.
#[must_use]
pub fn straighten_phrase_quotes(q: &str) -> std::borrow::Cow<'_, str> {
    if q.contains('"') || !q.contains(SMART_DOUBLE_QUOTES) {
        return std::borrow::Cow::Borrowed(q);
    }
    std::borrow::Cow::Owned(q.replace(SMART_DOUBLE_QUOTES, "\""))
}

/// Where a free-text term may start matching: at a word start by default,
/// anywhere when quoted or written `*term`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Word,
    Anywhere,
}

/// A trailing `*` is dropped: a word-start match already covers its prefix use.
fn search_term(value: &str, phrase: bool) -> (&str, Anchor) {
    if phrase {
        return (value, Anchor::Anywhere);
    }
    let bare = value.strip_suffix('*').unwrap_or(value);
    match bare.strip_prefix('*') {
        Some(rest) if !rest.is_empty() => (rest, Anchor::Anywhere),
        _ if bare.is_empty() => (value, Anchor::Anywhere),
        _ => (bare, Anchor::Word),
    }
}

/// `None` when `term`'s first character cannot start a word.
fn word_start_regex(term: &str) -> Option<String> {
    if !term.chars().next().is_some_and(is_word_char) {
        return None;
    }
    let mut out = String::from("\\m");
    for c in term.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    Some(out)
}

#[derive(Debug, Clone, Copy)]
struct TermBinds {
    like: usize,
    word: Option<usize>,
    /// Longest run of word characters, what a trigram can come from.
    word_run: usize,
    /// The term again, for the junction index, when it spans a word junction.
    junction: Option<usize>,
}

impl TermBinds {
    fn bind(params: &mut Vec<SqlParam>, term: &str, anchor: Anchor) -> Self {
        let like = ph_text(params, ilike_contains(term));
        let word = match anchor {
            Anchor::Word => word_start_regex(term).map(|re| ph_text(params, re)),
            Anchor::Anywhere => None,
        };
        let word_run = term
            .split(|c: char| !c.is_alphanumeric())
            .map(|w| w.chars().count())
            .max()
            .unwrap_or(0);
        Self { like, word, word_run, junction: None }
    }

    fn test(self, col: &str) -> String {
        self.word.map_or_else(
            || format!("{col} ILIKE ${}", self.like),
            |w| format!("{col} ILIKE ${} AND {col} ~* ${w}", self.like),
        )
    }
}

/// Free-text terms folded like the indexed chunks, and as typed for snippets
/// cut from unfolded text; terms that fold to nothing are dropped.
pub struct Terms {
    folded: Vec<String>,
    raw: Vec<String>,
    anchors: Vec<Anchor>,
}

impl Terms {
    /// Substring terms, as the in-conversation search matches them.
    #[must_use]
    pub fn of(terms: &[String]) -> Self {
        Self::collect(terms.iter().map(|t| (t.as_str(), Anchor::Anywhere)))
    }

    #[must_use]
    pub fn of_query(root: &cctui_query::Node) -> Self {
        Self::collect(root.free_text_leaves().into_iter().map(|(v, phrase)| search_term(v, phrase)))
    }

    fn collect<'a>(terms: impl Iterator<Item = (&'a str, Anchor)>) -> Self {
        let mut out = Self { folded: Vec::new(), raw: Vec::new(), anchors: Vec::new() };
        for (term, anchor) in terms {
            let folded = cctui_server_kernel::search_text::fold(term);
            if folded.is_empty() {
                continue;
            }
            out.folded.push(folded);
            out.raw.push(term.to_owned());
            out.anchors.push(anchor);
        }
        out
    }

    /// The `~*` recheck of each term, `''` (matching anything) where none applies.
    fn regexes(&self, terms: &[String]) -> Vec<String> {
        terms
            .iter()
            .zip(&self.anchors)
            .map(|(t, a)| match a {
                Anchor::Word => word_start_regex(t).unwrap_or_default(),
                Anchor::Anywhere => String::new(),
            })
            .collect()
    }

    const fn is_empty(&self) -> bool {
        self.folded.is_empty()
    }

    const fn len(&self) -> usize {
        self.folded.len()
    }

    /// What a snippet centres on: chunk text is folded, the rendered text is not.
    fn needles(&self) -> Vec<String> {
        self.anchored_needles().into_iter().map(|(n, _)| n).collect()
    }

    fn anchored_needles(&self) -> Vec<(String, Anchor)> {
        let folded = self.folded.iter().zip(&self.anchors);
        let raw = self.raw.iter().zip(&self.anchors).filter(|(r, _)| !self.folded.contains(r));
        folded.chain(raw).map(|(t, a)| (t.clone(), *a)).collect()
    }
}

fn is_statement_timeout(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(d) if d.code().as_deref() == Some("57014"))
}

/// A positional bind for the compiled query — kept typed so `pinned` binds a
/// real `bool` and every other leaf binds text (raw for `=`, `%…%` for ILIKE).
pub enum SqlParam {
    Text(String),
    Bool(bool),
}

fn ph_text(params: &mut Vec<SqlParam>, s: String) -> usize {
    params.push(SqlParam::Text(s));
    params.len()
}

/// SQL predicate for one fielded value. The bind is appended to `params` and
/// the returned string references it by its `$N` position (1-based). `None`
/// for a field matched as transcript text, with nothing bound.
fn leaf_predicate(field: &str, value: &str, params: &mut Vec<SqlParam>) -> Option<String> {
    let pred = match field {
        "machine" => {
            let p = ph_text(params, value.to_string());
            format!(
                "(lower(COALESCE(m.display_name, m.name)) = lower(${p}) \
                  OR lower(s.machine_id) = lower(${p}))"
            )
        }
        "account" => {
            let p = ph_text(params, value.to_string());
            format!(
                "EXISTS (SELECT 1 FROM session_tokens st \
                  JOIN account_providers ap ON ap.id = st.account_id \
                  JOIN accounts a ON a.id = ap.account_id \
                  WHERE st.session_id = s.id AND st.revoked_at IS NULL \
                  AND lower(a.name) = lower(${p}))"
            )
        }
        "tag" => {
            let p = ph_text(params, value.to_string());
            format!(
                "EXISTS (SELECT 1 FROM session_labels sl \
                  JOIN labels l ON l.id = sl.label_id \
                  WHERE sl.session_id = s.id AND lower(l.name) = lower(${p}))"
            )
        }
        "title" => {
            let p = ph_text(params, ilike_contains(value));
            format!("COALESCE(s.session_name, '') ILIKE ${p}")
        }
        "status" => {
            let p = ph_text(params, value.to_string());
            format!("lower(s.status) = lower(${p})")
        }
        "model" => {
            let p = ph_text(params, ilike_contains(value));
            format!("COALESCE(s.model, s.metadata->>'model', '') ILIKE ${p}")
        }
        "effort" => {
            let p = ph_text(params, value.to_string());
            format!("lower(COALESCE(s.effort, '')) = lower(${p})")
        }
        "adapter" => {
            let p = ph_text(params, value.to_string());
            format!("lower(COALESCE(s.adapter_id, '')) = lower(${p})")
        }
        "pinned" => {
            params.push(SqlParam::Bool(value.eq_ignore_ascii_case("true")));
            format!("s.pinned = ${}", params.len())
        }
        "schedule" => {
            let p = ph_text(params, value.to_string());
            format!(
                "EXISTS (SELECT 1 FROM session_runs sr \
                  WHERE sr.session_id = s.id AND lower(sr.preset_name) = lower(${p}))"
            )
        }
        "dir" => {
            let p = ph_text(params, ilike_contains(value));
            format!("s.working_dir ILIKE ${p}")
        }
        _ => return None,
    };
    Some(pred)
}

/// The free text a non-session field stands for. Transcript-scoped fields are
/// meaningful only to `/sessions/{id}/search`; across sessions they stay the
/// literal `field:value` text.
fn filter_text(field: &str, value: &str) -> String {
    match field {
        "role" | "tool" | "after" | "before" => format!("{field}:{value}"),
        _ => value.to_owned(),
    }
}

/// A query AST compiling into a `WHERE` fragment and its binds.
///
/// With `hoisted` set, each free-text leaf's transcript test becomes
/// membership in its own `hit_<k>` set (see [`hoisted_ctes`]), resolved once
/// over all chunks; otherwise each session is probed on its own.
struct Compiler {
    params: Vec<SqlParam>,
    hoisted: Option<Vec<TermBinds>>,
    /// Whether hoisted phrases may read the chunks through their junctions.
    junctions: bool,
}

impl Compiler {
    fn text_leaf(&mut self, term: &str, anchor: Anchor) -> String {
        let folded = cctui_server_kernel::search_text::fold(term);
        let mut t = TermBinds::bind(&mut self.params, &folded, anchor);
        if self.hoisted.is_none() {
            return free_text_predicate(t);
        }
        if self.junctions && spans_sure_junction(&folded) {
            t.junction = Some(ph_text(&mut self.params, folded));
        }
        let hoisted = self.hoisted.get_or_insert_default();
        hoisted.push(t);
        format!(
            "(({}) OR ({}) OR ({}) OR s.id IN (SELECT session_id FROM hit_{}))",
            t.test("s.id"),
            t.test("COALESCE(s.session_name, '')"),
            t.test("s.working_dir"),
            hoisted.len(),
        )
    }
}

/// Whether `search_phrase_junctions` finds a key in `term`: two adjacent words
/// whose ends the match cannot cut short of three characters.
fn spans_sure_junction(term: &str) -> bool {
    let words: Vec<usize> = term.to_lowercase().split(' ').map(|w| w.chars().count()).collect();
    let last = words.len() - 1;
    (0..last).any(|j| (j > 0 || words[0] >= 3) && (j + 1 < last || words[last] >= 3))
}

/// `WITH` items for a hoisting [`Compiler`]'s leaves: the sessions holding a
/// chunk that matches each, found through the chunk trigram index, or for a
/// phrase through its word junctions, whose few rare keys cost far less than
/// the trigram lists of its common words. `OFFSET 0` keeps the trigram index
/// out of the junction lookup.
fn hoisted_ctes(hoisted: &[TermBinds]) -> String {
    let items: Vec<String> = (1..)
        .zip(hoisted)
        .map(|(k, t)| {
            let chunks = t.junction.map_or_else(
                || "search_chunks c".to_owned(),
                |j| {
                    format!(
                        "(SELECT session_id, body FROM search_chunks \
                          WHERE search_junctions(body) @> search_phrase_junctions(${j}) \
                          OFFSET 0) c"
                    )
                },
            );
            format!(
                "hit_{k} AS MATERIALIZED (SELECT DISTINCT c.session_id FROM {chunks} WHERE {})",
                t.test("c.body")
            )
        })
        .collect();
    if items.is_empty() { String::new() } else { format!("WITH {} ", items.join(", ")) }
}

/// `(SELECT s.id)` must not be simplified to `s.id`: the wrapper keeps the
/// correlation as a Param, and a plain `s.id` lets the planner hoist the
/// sublink into a hashed subplan that rechecks every matching event in the
/// table rather than probing one session (13 s vs 0.35 s on 600k events).
///
/// `OFFSET 0` keeps the text test out of the index condition, so the GIN only
/// finds the session's chunks: a common term's trigram posting lists cost far
/// more per session than reading its few hundred chunks.
fn free_text_predicate(t: TermBinds) -> String {
    format!(
        "(({}) OR ({}) OR ({}) \
          OR EXISTS (SELECT 1 FROM (SELECT c.body FROM search_chunks c \
                                    WHERE c.session_id = (SELECT s.id) OFFSET 0) c \
                     WHERE {}))",
        t.test("s.id"),
        t.test("COALESCE(s.session_name, '')"),
        t.test("s.working_dir"),
        t.test("c.body"),
    )
}

fn compile_filter(filter: &cctui_query::Filter, c: &mut Compiler) -> String {
    let field = filter.field.as_str();
    let preds: Vec<String> = filter
        .values
        .iter()
        .map(|v| {
            leaf_predicate(field, v, &mut c.params)
                .unwrap_or_else(|| c.text_leaf(&filter_text(field, v), Anchor::Anywhere))
        })
        .collect();
    let joined = match preds.len() {
        0 => "TRUE".to_string(),
        1 => preds.into_iter().next().unwrap(),
        _ => format!("({})", preds.join(" OR ")),
    };
    if filter.op == cctui_query::FilterOp::Ne { format!("(NOT {joined})") } else { joined }
}

/// Walk the query AST into a parameterised SQL `WHERE` fragment,
/// pushing binds onto `params` in `$1…$N` order.
///
/// Fielded leaves become column
/// predicates / join-EXISTS, free text takes the `pg_trgm` path, and the
/// boolean/negation structure maps straight to `AND`/`OR`/`NOT`.
pub fn compile_node(node: &cctui_query::Node, params: &mut Vec<SqlParam>) -> String {
    let mut c = Compiler { params: std::mem::take(params), hoisted: None, junctions: false };
    let sql = compile_node_at(node, &mut c, 0);
    *params = c.params;
    sql
}

const MAX_COMPILE_DEPTH: usize = 4 * cctui_query::MAX_DEPTH + 8;

fn compile_node_at(node: &cctui_query::Node, c: &mut Compiler, depth: usize) -> String {
    use cctui_query::Node;
    if depth > MAX_COMPILE_DEPTH {
        return "FALSE".to_string();
    }
    match node {
        Node::Empty => "TRUE".to_string(),
        Node::Text { value, phrase } => {
            let (term, anchor) = search_term(value, *phrase);
            c.text_leaf(term, anchor)
        }
        Node::Filter { filter } => compile_filter(filter, c),
        Node::Not { child } => format!("(NOT {})", compile_node_at(child, c, depth + 1)),
        Node::And { children } => join_children(children, "AND", c, depth),
        Node::Or { children } => join_children(children, "OR", c, depth),
    }
}

fn join_children(
    children: &[cctui_query::Node],
    sep: &str,
    c: &mut Compiler,
    depth: usize,
) -> String {
    let preds: Vec<String> =
        children.iter().map(|child| compile_node_at(child, c, depth + 1)).collect();
    if preds.is_empty() {
        "TRUE".to_string()
    } else {
        format!("({})", preds.join(&format!(" {sep} ")))
    }
}

/// 400 for a raw search query too long to parse.
fn check_query_len(q: &str) -> Result<(), AppError> {
    if q.len() > cctui_query::MAX_QUERY_LEN {
        return Err(AppError::bad_request(format!(
            "query too long (max {} bytes)",
            cctui_query::MAX_QUERY_LEN
        )));
    }
    Ok(())
}

/// The best of a session's newest chunks matching any term, at most one row
/// per session, ranked by how many distinct terms it holds, then `ts_rank`.
///
/// `$1` is the session-id array, `$2…$n+1` the ILIKE patterns, `$n+2` the
/// terms the rank weighs, then the `~*` word-start rechecks, one per pattern
/// in the same order.
#[must_use]
pub fn snippet_sql(n_patterns: usize) -> String {
    let rank = n_patterns + 2;
    let re = n_patterns + 3;
    let hit = |col: &str, like: usize, r: usize| format!("({col} ILIKE ${like} AND {col} ~* ${r})");
    let each = |col: &str, like: usize, r: usize| {
        (0..n_patterns).map(|k| hit(col, like + k, r + k)).collect::<Vec<_>>()
    };
    let any = each("c.body", 2, re).join(" OR ");
    let held = each("m.body", 2, re).iter().map(|h| format!("{h}::int")).collect::<Vec<_>>();
    let every = if n_patterns > 1 {
        format!(
            " UNION ALL ( \
               SELECT c.body, c.event_id FROM search_chunks c \
               WHERE c.session_id = sid AND {} \
               ORDER BY c.event_id DESC LIMIT 1)",
            each("c.body", 2, re).join(" AND ")
        )
    } else {
        String::new()
    };
    format!(
        "SELECT sid, hit.body, hit.event_id FROM unnest($1::text[]) AS sid \
         CROSS JOIN LATERAL ( \
           SELECT m.body, m.event_id FROM ( \
             (SELECT c.body, c.event_id FROM search_chunks c \
              WHERE c.session_id = sid AND ({any}) \
              ORDER BY c.event_id DESC LIMIT {SNIPPET_CANDIDATES}){every} \
           ) m \
           ORDER BY ({}) DESC, \
                    ts_rank(to_tsvector('simple', m.body), plainto_tsquery('simple', ${rank})) DESC, \
                    m.event_id DESC \
           LIMIT 1 \
         ) hit",
        held.join(" + ")
    )
}

/// One `(session id, chunk text, event id)` per session of `ids` with a hit.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn fetch_snippets(
    pool: &sqlx::PgPool,
    ids: &[String],
    terms: &Terms,
) -> Result<Vec<(String, String, i64)>, sqlx::Error> {
    let sql = snippet_sql(terms.len());
    let mut query = sqlx::query_as::<_, (String, String, i64)>(sqlx::AssertSqlSafe(sql)).bind(ids);
    for t in &terms.folded {
        query = query.bind(ilike_contains(t));
    }
    query = query.bind(terms.folded.join(" "));
    for re in terms.regexes(&terms.folded) {
        query = query.bind(re);
    }
    query.fetch_all(pool).await
}

/// Build a ~200-char snippet of `text` centered on the earliest case-insensitive
/// occurrence of any `needle`, so the UI can show why a session matched.
#[must_use]
pub fn make_snippet(text: &str, needles: &[String]) -> String {
    let anywhere: Vec<(String, Anchor)> =
        needles.iter().map(|n| (n.clone(), Anchor::Anywhere)).collect();
    anchored_snippet(text, &anywhere)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Byte offset of the first `needle` in `hay` that honours `anchor`, as the
/// `~*` recheck does: a word-start term only counts where no word character
/// precedes it, unless its own first character cannot start a word.
fn find_term(hay: &str, needle: &str, anchor: Anchor) -> Option<usize> {
    let anchored = anchor == Anchor::Word && needle.chars().next().is_some_and(is_word_char);
    if !anchored {
        return hay.find(needle);
    }
    hay.match_indices(needle)
        .map(|(i, _)| i)
        .find(|&i| !hay[..i].chars().next_back().is_some_and(is_word_char))
}

/// [`make_snippet`] centred on the earliest hit each needle's [`Anchor`] allows.
fn anchored_snippet(text: &str, needles: &[(String, Anchor)]) -> String {
    const WINDOW: usize = 200;
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let hay = collapsed.to_lowercase();
    let match_byte = needles
        .iter()
        .filter_map(|(n, a)| find_term(&hay, &n.to_lowercase(), *a))
        .min()
        .unwrap_or(0);
    let match_char = hay[..match_byte].chars().count();
    let start = match_char.saturating_sub(WINDOW / 2);

    let mut offsets = collapsed.char_indices().map(|(i, _)| i).skip(start);
    let start_byte = offsets.next().unwrap_or(collapsed.len());
    let end_byte = offsets.nth(WINDOW - 1).unwrap_or(collapsed.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&collapsed[start_byte..end_byte]);
    if end_byte < collapsed.len() {
        out.push('…');
    }
    out
}

/// `GET /sessions/search?q=…&include_archived=…&limit=…&cursor=…`.
///
/// Full-transcript search, scoped to live or all sessions; with an empty `q`
/// and `include_archived=true` it browses the archive. Returns the same
/// `SessionListItem` shape as the list (so clients reuse `SessionCard`), each
/// carrying a `match_snippet` when the hit was in the transcript.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn search_sessions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(params): Query<SearchParams>,
) -> Result<Json<SessionListResponse>, AppError> {
    check_query_len(&params.q)?;
    let uid = ctx.owner_filter();
    // Parse the raw `q` into the AST. A blank query → `Empty` → browse.
    // A plain keyword parses to a single free-text leaf, so back-compat holds.
    let root = cctui_query::parse(&straighten_phrase_quotes(params.q.trim()));
    let browse = root.is_empty();
    if !browse && !state.config().features.contains(Feature::TranscriptSearch) {
        return Err(AppError::bad_request(TRANSCRIPT_SEARCH_OFF));
    }
    if browse && !params.include_archived {
        return Ok(Json(SessionListResponse::default()));
    }
    let page = SearchPage {
        limit: params.limit.unwrap_or(SEARCH_DEFAULT_LIMIT).clamp(1, SEARCH_MAX_LIMIT),
        offset: params.offset.unwrap_or(0).max(0),
        cursor: params.cursor.as_deref().and_then(parse_search_cursor),
        uid,
        exclude_dispatched: params.exclude_dispatched,
        started_by: params.started_by,
    };
    let found = if browse {
        browse_archive(state.pool(), &page).await?
    } else {
        // Live-only scope normally drops archived rows, but a session that's
        // currently live in the in-memory registry (e.g. a dispatched worker
        // auto-archived in the DB while still running) must stay searchable —
        // the bucketed live list surfaces those via the registry, so search
        // would otherwise be the one place they vanish.
        let live_ids: Option<Vec<String>> = if params.include_archived {
            None
        } else {
            let registry = state.registry().read().await;
            Some(registry.list().into_iter().map(|h| h.session.id.clone()).collect())
        };
        scan_matches(state.pool(), &root, live_ids.as_deref(), &page).await?
    };

    let mut with_ts: Vec<(DateTime<Utc>, SessionListItem)> =
        found.rows.into_iter().map(|row| (row.registered_at, db_list_item(row))).collect();
    screen_hidden(&state, &ctx, &mut with_ts).await?;

    // Sessions matched only by id/name/dir have no transcript hit and keep
    // `match_snippet = None`.
    let terms = Terms::of_query(&root);
    let ids: Vec<String> = with_ts.iter().map(|(_, s)| s.id.clone()).collect();
    let snippets = async {
        if browse || ids.is_empty() || terms.is_empty() {
            return Ok(Vec::new());
        }
        fetch_snippets(state.pool(), &ids, &terms).await.map_err(AppError::from)
    };
    let (mut sessions, snippet_rows) =
        tokio::try_join!(enrich_and_sort(&state, Some(ctx.user_id), with_ts), snippets)?;
    attach_transcript_hits(&mut sessions, snippet_rows, &terms.anchored_needles());

    let parents = fetch_parent_stubs(state.pool(), &missing_parent_ids(&sessions), uid).await?;
    Ok(Json(SessionListResponse {
        sessions,
        parents,
        next_cursor: found.next_cursor,
        partial: found.partial,
        total: found.total,
    }))
}

use cctui_proto::api::SearchTotal;

/// One requested page: size, legacy offset, keyset cursor, owner scope and
/// the dispatched-session exclusion.
pub struct SearchPage {
    pub limit: i64,
    pub offset: i64,
    pub cursor: Option<(DateTime<Utc>, String)>,
    pub uid: Option<uuid::Uuid>,
    pub exclude_dispatched: bool,
    pub started_by: StartedBy,
}

impl SearchPage {
    const fn first(&self) -> bool {
        self.cursor.is_none() && self.offset == 0
    }

    fn total(&self, count: usize, at_least: bool) -> Option<SearchTotal> {
        self.first().then(|| search_total(count, at_least))
    }
}

pub struct FoundPage {
    pub rows: Vec<DbSession>,
    pub next_cursor: Option<String>,
    pub partial: bool,
    pub total: Option<SearchTotal>,
}

/// Matches counted past a full first page before the count reads "N+".
const SEARCH_COUNT_CAP: usize = 500;
/// Extra time the count may take once the page is full, within [`SEARCH_BUDGET`].
const SEARCH_COUNT_BUDGET: std::time::Duration = std::time::Duration::from_millis(300);

fn search_total(count: usize, at_least: bool) -> SearchTotal {
    SearchTotal { count: u32::try_from(count).unwrap_or(u32::MAX), at_least }
}

/// `s` (joined to its machine as `m`) runs on a dispatch/ephemeral machine and
/// is not pinned, or nests under such a parent. Forks and follow-ups list as
/// their own rows, so their parent does not decide.
const DISPATCHED_SQL: &str = concat!(
    "((NOT s.pinned AND COALESCE(m.kind, '') IN ('dispatch', 'ephemeral')) \
     OR (",
    nests_under_parent!("s"),
    " \
         AND EXISTS (SELECT 1 FROM sessions p JOIN machines pm ON pm.id = p.machine_uuid \
                     WHERE p.id = s.parent_id AND NOT p.pinned \
                       AND pm.kind IN ('dispatch', 'ephemeral'))))"
);

fn row_filter(page: &SearchPage) -> String {
    let dispatched =
        if page.exclude_dispatched { format!(" AND NOT {DISPATCHED_SQL}") } else { String::new() };
    dispatched + page.started_by.filter()
}

/// `<registered_at µs>:<session id>`, the keyset position of a row in the
/// newest-first order.
fn search_cursor(registered_at: DateTime<Utc>, id: &str) -> String {
    format!("{}:{id}", registered_at.timestamp_micros())
}

#[must_use]
pub fn parse_search_cursor(raw: &str) -> Option<(DateTime<Utc>, String)> {
    let (micros, id) = raw.split_once(':')?;
    let at = DateTime::from_timestamp_micros(micros.parse().ok()?)?;
    (!id.is_empty()).then(|| (at, id.to_owned()))
}

/// When a row of the archive browse was archived; rows archived before the
/// time was recorded fall back to their registration.
const ARCHIVE_KEY_SQL: &str = "COALESCE(s.archived_at, s.registered_at)";

/// Archived sessions, most recently archived first; the cursor is the
/// [`ARCHIVE_KEY_SQL`] position. `$3` scopes to the caller (NULL = admin).
#[tracing::instrument(target = "otel", skip_all)]
async fn browse_archive(pool: &sqlx::PgPool, page: &SearchPage) -> Result<FoundPage, AppError> {
    let sql = format!(
        "{DB_SESSION_SELECT} WHERE s.status = 'archived' \
         AND ($3::uuid IS NULL OR m.user_id = $3) \
         AND ($4::timestamptz IS NULL OR ({ARCHIVE_KEY_SQL}, s.id) < ($4, $5)){} \
         ORDER BY {ARCHIVE_KEY_SQL} DESC, s.id DESC LIMIT $1 OFFSET $2",
        row_filter(page)
    );
    let offset = if page.cursor.is_some() { 0 } else { page.offset };
    let rows: Vec<DbSession> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(page.limit)
        .bind(offset)
        .bind(page.uid)
        .bind(page.cursor.as_ref().map(|c| c.0))
        .bind(page.cursor.as_ref().map(|c| c.1.as_str()))
        .fetch_all(pool)
        .await?;
    let full = usize::try_from(page.limit).is_ok_and(|l| rows.len() >= l);
    let next_cursor = rows
        .last()
        .filter(|_| full)
        .map(|r| search_cursor(r.archived_at.unwrap_or(r.registered_at), &r.id));
    Ok(FoundPage { rows, next_cursor, partial: false, total: None })
}

/// The next [`SEARCH_WINDOW`] in-scope sessions after `$2/$3`, newest first.
/// `$1` owner, `$4` window size, `$5` live registry ids when live-only.
fn search_window_sql(live_only: bool, page: &SearchPage) -> String {
    let scope = if live_only {
        format!("({} OR s.id = ANY($5))", live_sessions_predicate!("s"))
    } else {
        "TRUE".to_owned()
    };
    format!(
        "SELECT s.id, s.registered_at FROM sessions s \
         LEFT JOIN machines m ON m.id = s.machine_uuid \
         WHERE ({scope}) AND ($1::uuid IS NULL OR m.user_id = $1) \
           AND ($2::timestamptz IS NULL OR (s.registered_at, s.id) < ($2, $3)){} \
         ORDER BY s.registered_at DESC, s.id DESC LIMIT $4",
        row_filter(page)
    )
}

/// The statements one search scan runs per window, and their AST binds; the
/// window's ids bind last.
struct Scan<'a> {
    window_sql: String,
    match_sql: String,
    count_sql: String,
    params: Vec<SqlParam>,
    live_ids: Option<&'a [String]>,
    uid: Option<uuid::Uuid>,
}

type Window = Vec<(String, DateTime<Utc>)>;

impl<'a> Scan<'a> {
    fn compile(
        root: &cctui_query::Node,
        live_ids: Option<&'a [String]>,
        page: &SearchPage,
    ) -> Self {
        let mut params: Vec<SqlParam> = Vec::new();
        let where_sql = compile_node(root, &mut params);
        let ids = params.len() + 1;
        Self {
            window_sql: search_window_sql(live_ids.is_some(), page),
            match_sql: format!(
                "{DB_SESSION_SELECT} WHERE s.id = ANY(${ids}) AND ({where_sql}) \
                 ORDER BY s.registered_at DESC, s.id DESC"
            ),
            count_sql: format!(
                "SELECT count(*) FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
                 WHERE s.id = ANY(${ids}) AND ({where_sql})"
            ),
            params,
            live_ids,
            uid: page.uid,
        }
    }

    async fn window(
        &self,
        conn: &mut sqlx::PgConnection,
        after: Option<&(DateTime<Utc>, String)>,
    ) -> Result<Window, sqlx::Error> {
        let sql = sqlx::AssertSqlSafe(self.window_sql.clone());
        let mut q = sqlx::query_as::<_, (String, DateTime<Utc>)>(sql)
            .bind(self.uid)
            .bind(after.map(|c| c.0))
            .bind(after.map(|c| c.1.clone()))
            .bind(SEARCH_WINDOW);
        if let Some(live) = self.live_ids {
            q = q.bind(live);
        }
        q.fetch_all(conn).await
    }

    async fn matches(
        &self,
        conn: &mut sqlx::PgConnection,
        ids: &[String],
    ) -> Result<Vec<DbSession>, sqlx::Error> {
        let mut q = sqlx::query_as::<_, DbSession>(sqlx::AssertSqlSafe(self.match_sql.clone()));
        for p in &self.params {
            q = match p {
                SqlParam::Text(s) => q.bind(s.clone()),
                SqlParam::Bool(b) => q.bind(*b),
            };
        }
        q.bind(ids).fetch_all(conn).await
    }

    async fn count(
        &self,
        conn: &mut sqlx::PgConnection,
        ids: &[String],
    ) -> Result<i64, sqlx::Error> {
        let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(self.count_sql.clone()));
        for p in &self.params {
            q = match p {
                SqlParam::Text(s) => q.bind(s.clone()),
                SqlParam::Bool(b) => q.bind(*b),
            };
        }
        q.bind(ids).fetch_one(conn).await
    }
}

/// The last position of a window and whether it was the last window.
fn window_end(window: &[(String, DateTime<Utc>)]) -> Option<((DateTime<Utc>, String), bool)> {
    let exhausted = usize::try_from(SEARCH_WINDOW).is_ok_and(|w| window.len() < w);
    window.last().map(|(id, at)| ((*at, id.clone()), exhausted))
}

/// Count `found` plus the matches of the windows from `resume` on, up to
/// [`SEARCH_COUNT_CAP`] and within [`SEARCH_COUNT_BUDGET`] (never past
/// `deadline`); either limit makes the total `at_least`.
#[tracing::instrument(target = "otel", skip_all)]
async fn count_rest(
    conn: &mut sqlx::PgConnection,
    scan: &Scan<'_>,
    found: usize,
    mut resume: Option<(DateTime<Utc>, String)>,
    deadline: std::time::Instant,
) -> Result<SearchTotal, sqlx::Error> {
    let stop = deadline.min(std::time::Instant::now() + SEARCH_COUNT_BUDGET);
    let mut count = found;
    loop {
        if count >= SEARCH_COUNT_CAP {
            return Ok(search_total(SEARCH_COUNT_CAP, true));
        }
        let Some(after) = resume.take() else {
            return Ok(search_total(count, false));
        };
        if std::time::Instant::now() >= stop {
            return Ok(search_total(count, true));
        }
        let window = match scan.window(conn, Some(&after)).await {
            Ok(w) => w,
            Err(e) if is_statement_timeout(&e) => return Ok(search_total(count, true)),
            Err(e) => return Err(e),
        };
        let Some((last, exhausted)) = window_end(&window) else {
            return Ok(search_total(count, false));
        };
        let ids: Vec<String> = window.into_iter().map(|(id, _)| id).collect();
        match scan.count(conn, &ids).await {
            Ok(n) => count += usize::try_from(n).unwrap_or(0),
            Err(e) if is_statement_timeout(&e) => return Ok(search_total(count, true)),
            Err(e) => return Err(e),
        }
        resume = (!exhausted).then_some(last);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchPath {
    Index,
    Scan,
}

/// One page of matches from [`search_matches`].
pub async fn scan_matches(
    pool: &sqlx::PgPool,
    root: &cctui_query::Node,
    live_ids: Option<&[String]>,
    page: &SearchPage,
) -> Result<FoundPage, AppError> {
    Ok(search_matches(pool, root, live_ids, page).await?.0)
}

/// How long the winner of the search race waits to cancel the loser's statement.
const CANCEL_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// The Postgres backend a search racer's transaction runs on. Dropping a racer
/// does not stop its statement on the server, so the loser is cancelled.
#[derive(Default)]
pub struct Racer(std::sync::atomic::AtomicI32);

impl Racer {
    /// Sets the transaction's `statement_timeout` and records its backend.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn enlist(
        &self,
        conn: &mut sqlx::PgConnection,
        timeout: std::time::Duration,
    ) -> Result<(), sqlx::Error> {
        let pid = statement_timeout(conn, timeout).await?;
        self.0.store(pid, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Cancels the racer's running statement, if any. Must run while the
    /// racer still holds its connection, so the pid cannot have been handed
    /// to another request.
    #[tracing::instrument(target = "otel", skip_all)]
    pub async fn cancel(&self, pool: &sqlx::PgPool) -> bool {
        let pid = self.0.load(std::sync::atomic::Ordering::Relaxed);
        if pid == 0 {
            return false;
        }
        let cancel = sqlx::query_scalar::<_, bool>("SELECT pg_cancel_backend($1)").bind(pid);
        match tokio::time::timeout(CANCEL_WAIT, cancel.fetch_one(pool)).await {
            Ok(Ok(sent)) => sent,
            Ok(Err(e)) => {
                tracing::debug!(error = %e, pid, "search: cancelling the losing statement failed");
                false
            }
            Err(_) => {
                tracing::debug!(pid, "search: cancelling the losing statement timed out");
                false
            }
        }
    }
}

/// Sets `statement_timeout` for the rest of the transaction; returns its backend pid.
#[tracing::instrument(target = "otel", skip_all)]
async fn statement_timeout(
    conn: &mut sqlx::PgConnection,
    timeout: std::time::Duration,
) -> Result<i32, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_backend_pid() FROM set_config('statement_timeout', $1, true)")
        .bind(format!("{}ms", timeout.as_millis().max(1)))
        .fetch_one(conn)
        .await
}

/// Races the chunk index against [`window_matches`], keeping the first
/// complete page and cancelling the other racer's statement.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn search_matches(
    pool: &sqlx::PgPool,
    root: &cctui_query::Node,
    live_ids: Option<&[String]>,
    page: &SearchPage,
) -> Result<(FoundPage, SearchPath), AppError> {
    let started = std::time::Instant::now();
    let (scan_racer, index_racer) = (Racer::default(), Racer::default());
    let mut scan =
        Box::pin(window_scan(pool, root, live_ids, page, started + SEARCH_BUDGET, &scan_racer));
    let query = IndexQuery::for_pool(pool, root).await;
    let (found, loser) = if query.indexable() {
        let mut index = Box::pin(query.run(pool, live_ids, page, SEARCH_BUDGET, &index_racer));
        let raced = tokio::select! {
            indexed = &mut index => match indexed {
                Ok(Some(found)) => ((found, SearchPath::Index), Some(&scan_racer)),
                Ok(None) => ((scan.await?, SearchPath::Scan), None),
                Err(e) => {
                    tracing::warn!(error = %e, "search: chunk index failed, keeping the scan");
                    ((scan.await?, SearchPath::Scan), None)
                }
            },
            scanned = &mut scan => {
                let scanned = scanned?;
                if scanned.partial {
                    match index.await {
                        Ok(Some(found)) => ((found, SearchPath::Index), None),
                        Ok(None) => ((scanned, SearchPath::Scan), None),
                        Err(e) => {
                            tracing::warn!(error = %e, "search: chunk index failed, keeping the scan");
                            ((scanned, SearchPath::Scan), None)
                        }
                    }
                } else {
                    ((scanned, SearchPath::Scan), Some(&index_racer))
                }
            }
        };
        if let Some(loser) = raced.1 {
            loser.cancel(pool).await;
        }
        raced
    } else {
        ((scan.await?, SearchPath::Scan), None)
    };
    tracing::debug!(
        path = ?found.1,
        partial = found.0.partial,
        cancelled = loser.is_some(),
        elapsed_ms = started.elapsed().as_millis(),
        "search page"
    );
    Ok(found)
}

static JUNCTIONS_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether `idx_search_chunks_junctions` is valid; remembered once it is.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn junctions_ready(pool: &sqlx::PgPool) -> bool {
    use std::sync::atomic::Ordering;
    if JUNCTIONS_READY.load(Ordering::Relaxed) {
        return true;
    }
    let ready = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM pg_index \
          WHERE indexrelid = to_regclass('public.idx_search_chunks_junctions') \
            AND indisvalid AND indisready)",
    )
    .fetch_one(pool)
    .await
    .unwrap_or(false);
    JUNCTIONS_READY.store(ready, Ordering::Relaxed);
    ready
}

/// A term shorter than this has no trigram to narrow the chunk index by.
const MIN_TRIGRAM_CHARS: usize = 3;

/// The query compiled for the chunk index, each free-text leaf hoisted.
struct IndexQuery {
    where_sql: String,
    params: Vec<SqlParam>,
    terms: Vec<TermBinds>,
}

impl IndexQuery {
    fn compile(root: &cctui_query::Node, junctions: bool) -> Self {
        let mut c = Compiler { params: Vec::new(), hoisted: Some(Vec::new()), junctions };
        let where_sql = compile_node_at(root, &mut c, 0);
        Self { where_sql, params: c.params, terms: c.hoisted.unwrap_or_default() }
    }

    /// Phrases go through their junctions only once that index is valid: a
    /// populated database builds it out of band.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn for_pool(pool: &sqlx::PgPool, root: &cctui_query::Node) -> Self {
        let query = Self::compile(root, true);
        if query.terms.iter().any(|t| t.junction.is_some()) && !junctions_ready(pool).await {
            return Self::compile(root, false);
        }
        query
    }

    fn sql(&self, live_only: bool, page: &SearchPage) -> String {
        index_sql(&hoisted_ctes(&self.terms), &self.where_sql, self.params.len(), live_only, page)
    }

    fn indexable(&self) -> bool {
        self.terms.iter().all(|t| t.word_run >= MIN_TRIGRAM_CHARS)
    }

    /// `None` when the statement outlives `timeout` or is cancelled.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn run(
        &self,
        pool: &sqlx::PgPool,
        live_ids: Option<&[String]>,
        page: &SearchPage,
        timeout: std::time::Duration,
        racer: &Racer,
    ) -> Result<Option<FoundPage>, AppError> {
        let sql = self.sql(live_ids.is_some(), page);
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for p in &self.params {
            q = match p {
                SqlParam::Text(s) => q.bind(s.clone()),
                SqlParam::Bool(b) => q.bind(*b),
            };
        }
        q = q
            .bind(page.uid)
            .bind(page.cursor.as_ref().map(|c| c.0))
            .bind(page.cursor.as_ref().map(|c| c.1.clone()))
            .bind(page.limit.saturating_add(1))
            .bind(if page.cursor.is_some() { 0 } else { page.offset });
        if let Some(live) = live_ids {
            q = q.bind(live);
        }
        let mut tx = pool.begin().await?;
        racer.enlist(&mut tx, timeout).await?;
        let rows = match q.fetch_all(&mut *tx).await {
            Ok(rows) => rows,
            Err(e) if is_statement_timeout(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        tx.commit().await?;
        index_page(&rows, page).map(Some).map_err(Into::into)
    }
}

/// The chunk-index statement of `root` and the binds of its query, which
/// [`index_sql`]'s page binds follow.
#[must_use]
pub fn index_statement(
    root: &cctui_query::Node,
    live_only: bool,
    page: &SearchPage,
) -> (String, Vec<SqlParam>) {
    let query = IndexQuery::compile(root, true);
    (query.sql(live_only, page), query.params)
}

/// The chunk-index page alone; `None` when a term is too short for the
/// trigram index or the statement outlives [`SEARCH_BUDGET`].
#[tracing::instrument(target = "otel", skip_all)]
pub async fn index_matches(
    pool: &sqlx::PgPool,
    root: &cctui_query::Node,
    live_ids: Option<&[String]>,
    page: &SearchPage,
) -> Result<Option<FoundPage>, AppError> {
    let query = IndexQuery::for_pool(pool, root).await;
    if !query.indexable() {
        return Ok(None);
    }
    query.run(pool, live_ids, page, SEARCH_BUDGET, &Racer::default()).await
}

/// `$1…$n` are the compiled query's binds, then owner, cursor position, row
/// limit, offset and, when live-only, the live registry ids.
fn index_sql(ctes: &str, where_sql: &str, n: usize, live_only: bool, page: &SearchPage) -> String {
    let (uid, at, id, limit, offset, live) = (n + 1, n + 2, n + 3, n + 4, n + 5, n + 6);
    let scope = if live_only {
        format!("({} OR s.id = ANY(${live}))", live_sessions_predicate!("s"))
    } else {
        "TRUE".to_owned()
    };
    format!(
        "{ctes}SELECT q.*, count(*) OVER () AS match_total FROM ( \
           {DB_SESSION_SELECT} WHERE ({scope}) AND (${uid}::uuid IS NULL OR m.user_id = ${uid}) \
           AND (${at}::timestamptz IS NULL OR (s.registered_at, s.id) < (${at}, ${id})){} \
           AND ({where_sql})) q \
         ORDER BY q.registered_at DESC, q.id DESC LIMIT ${limit} OFFSET ${offset}",
        row_filter(page)
    )
}

/// The page out of [`index_sql`]'s rows, which run one past the limit when
/// more follow.
fn index_page(rows: &[sqlx::postgres::PgRow], page: &SearchPage) -> Result<FoundPage, sqlx::Error> {
    use sqlx::{FromRow, Row};
    let want = usize::try_from(page.limit).unwrap_or(1);
    let matched = match rows.first() {
        Some(r) => usize::try_from(r.try_get::<i64, _>("match_total")?).unwrap_or(0),
        None => 0,
    };
    let found: Vec<DbSession> =
        rows.iter().take(want).map(DbSession::from_row).collect::<Result<_, _>>()?;
    let next_cursor =
        found.last().filter(|_| rows.len() > want).map(|r| search_cursor(r.registered_at, &r.id));
    let total = page.total(matched.min(SEARCH_COUNT_CAP), matched >= SEARCH_COUNT_CAP);
    Ok(FoundPage { rows: found, next_cursor, partial: false, total })
}

/// Walk in-scope sessions newest first, one window per statement, testing the
/// compiled query against each window until the page is full, the sessions
/// run out, or `deadline` passes; the last returns what was found with
/// `partial` set and a cursor to resume from.
///
/// A first page that fills
/// goes on counting the matches past it with [`count_rest`].
#[allow(clippy::too_long_first_doc_paragraph)]
pub async fn window_matches(
    pool: &sqlx::PgPool,
    root: &cctui_query::Node,
    live_ids: Option<&[String]>,
    page: &SearchPage,
    deadline: std::time::Instant,
) -> Result<FoundPage, AppError> {
    window_scan(pool, root, live_ids, page, deadline, &Racer::default()).await
}

#[tracing::instrument(target = "otel", skip_all)]
async fn window_scan(
    pool: &sqlx::PgPool,
    root: &cctui_query::Node,
    live_ids: Option<&[String]>,
    page: &SearchPage,
    deadline: std::time::Instant,
    racer: &Racer,
) -> Result<FoundPage, AppError> {
    let scan = Scan::compile(root, live_ids, page);
    let want = usize::try_from(page.limit).unwrap_or(1);
    let mut skip =
        if page.cursor.is_some() { 0 } else { usize::try_from(page.offset).unwrap_or(0) };
    let mut cursor = page.cursor.clone();
    let mut rows: Vec<DbSession> = Vec::new();
    let mut tx = pool.begin().await?;
    racer.enlist(&mut tx, SEARCH_STATEMENT_LIMIT).await?;
    let partial = |rows: Vec<DbSession>, cursor: Option<(DateTime<Utc>, String)>| FoundPage {
        total: page.total(rows.len(), true),
        rows,
        next_cursor: cursor.map(|(at, id)| search_cursor(at, &id)),
        partial: true,
    };
    let done = |rows: Vec<DbSession>| FoundPage {
        total: page.total(rows.len(), false),
        rows,
        next_cursor: None,
        partial: false,
    };
    loop {
        let window = match scan.window(&mut tx, cursor.as_ref()).await {
            Ok(w) => w,
            Err(e) if is_statement_timeout(&e) => return Ok(partial(rows, cursor)),
            Err(e) => return Err(e.into()),
        };
        let Some((last, exhausted)) = window_end(&window) else {
            return Ok(done(rows));
        };
        let ids: Vec<String> = window.into_iter().map(|(id, _)| id).collect();
        let mut found = match scan.matches(&mut tx, &ids).await {
            Ok(f) => f.into_iter(),
            Err(e) if is_statement_timeout(&e) => return Ok(partial(rows, cursor)),
            Err(e) => return Err(e.into()),
        };
        for row in found.by_ref() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            rows.push(row);
            if rows.len() >= want {
                break;
            }
        }
        if rows.len() >= want {
            let next_cursor = rows.last().map(|r| search_cursor(r.registered_at, &r.id));
            let total = if page.first() {
                let (seen, resume) = (rows.len() + found.len(), (!exhausted).then_some(last));
                Some(count_rest(&mut tx, &scan, seen, resume, deadline).await?)
            } else {
                None
            };
            return Ok(FoundPage { rows, next_cursor, partial: false, total });
        }
        if exhausted {
            return Ok(done(rows));
        }
        cursor = Some(last);
        if std::time::Instant::now() >= deadline {
            return Ok(partial(rows, cursor));
        }
    }
}

/// Parents a page's nesting children point at but the page doesn't carry.
fn missing_parent_ids(sessions: &[SessionListItem]) -> Vec<String> {
    let here: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let mut out: Vec<String> = Vec::new();
    for s in sessions {
        let relation = s.metadata.get("relation").and_then(serde_json::Value::as_str);
        let Some(pid) = s.parent_id.as_deref() else {
            continue;
        };
        if matches!(relation, Some("fork" | "followup" | "detached")) || here.contains(pid) {
            continue;
        }
        if !out.iter().any(|p| p == pid) {
            out.push(pid.to_owned());
        }
    }
    out
}

#[derive(sqlx::FromRow)]
struct ParentStubRow {
    id: String,
    session_name: Option<String>,
    working_dir: String,
    status: String,
    registered_at: DateTime<Utc>,
    last_heartbeat: DateTime<Utc>,
}

#[tracing::instrument(target = "otel", skip_all)]
async fn fetch_parent_stubs(
    pool: &sqlx::PgPool,
    ids: &[String],
    uid: Option<uuid::Uuid>,
) -> Result<Vec<SessionParentStub>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<ParentStubRow> = sqlx::query_as(
        "SELECT s.id, s.session_name, s.working_dir, s.status, s.registered_at, s.last_heartbeat \
         FROM sessions s LEFT JOIN machines m ON m.id = s.machine_uuid \
         WHERE s.id = ANY($1) AND ($2::uuid IS NULL OR m.user_id = $2)",
    )
    .bind(ids)
    .bind(uid)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SessionParentStub {
            status: resolve_status_liveness(&r.status, r.registered_at, r.last_heartbeat).0,
            id: r.id,
            name: r.session_name,
            working_dir: r.working_dir,
        })
        .collect())
}

/// Sessions with no matching event keep both fields `None`; clients read that
/// as an id/name/dir-only match and open the drawer normally.
fn attach_transcript_hits(
    sessions: &mut [SessionListItem],
    rows: Vec<(String, String, i64)>,
    terms: &[(String, Anchor)],
) {
    let mut by_session: std::collections::HashMap<String, (String, i64)> = rows
        .into_iter()
        .map(|(id, text, seq)| (id, (anchored_snippet(&text, terms), seq)))
        .collect();
    for s in sessions {
        if let Some((snippet, seq)) = by_session.remove(&s.id) {
            s.match_snippet = Some(snippet);
            s.match_seq = Some(seq);
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct FieldValuesParams {
    pub field: String,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
}

const FIELD_VALUES_LIMIT: i64 = 50;

/// DISTINCT-values query for a dynamic autocomplete field.
///
/// Trailing binds are
/// `$N+1` = owner uuid, `$N+2` = the `q` ILIKE pattern (after the `$1..$N` from
/// `context`). Empty/whitespace `context` parses to `TRUE` (context-free).
#[must_use]
pub fn field_values_sql(field: &str, context: &str) -> Option<(String, Vec<SqlParam>)> {
    let (joins, value_expr, guard): (&str, &str, &str) = match field {
        "machine" => (
            "",
            "COALESCE(m.display_name, m.name)",
            "m.kind = 'persistent' AND m.deleted_at IS NULL",
        ),
        "account" => (
            "JOIN session_tokens st ON st.session_id = s.id AND st.revoked_at IS NULL \
             JOIN account_providers ap ON ap.id = st.account_id \
             JOIN accounts a ON a.id = ap.account_id",
            "a.name",
            "TRUE",
        ),
        "tag" => (
            "JOIN session_labels sl ON sl.session_id = s.id \
             JOIN labels l ON l.id = sl.label_id",
            "l.name",
            "TRUE",
        ),
        "schedule" => (
            "JOIN session_runs sr ON sr.session_id = s.id",
            "sr.preset_name",
            "sr.preset_name <> ''",
        ),
        "model" => (
            "",
            "COALESCE(s.model, s.metadata->>'model')",
            "COALESCE(s.model, s.metadata->>'model', '') <> ''",
        ),
        _ => return None,
    };

    let mut ctx_params: Vec<SqlParam> = Vec::new();
    let context_sql = compile_node(&cctui_query::parse(context.trim()), &mut ctx_params);
    let n = ctx_params.len();
    let (ui, qi) = (n + 1, n + 2);
    let sql = format!(
        "SELECT DISTINCT {value_expr} AS v \
         FROM sessions s \
         LEFT JOIN machines m ON m.id = s.machine_uuid \
         {joins} \
         WHERE ({context_sql}) AND ({guard}) \
         AND (${ui}::uuid IS NULL OR m.user_id = ${ui}) \
         AND (${qi}::text IS NULL OR {value_expr} ILIKE ${qi}) \
         ORDER BY v LIMIT {FIELD_VALUES_LIMIT}"
    );
    Some((sql, ctx_params))
}

/// `GET /sessions/search/values?field=…&q=…`: autocomplete suggestions
/// for a search field.
///
/// Static enums come from the query registry; dynamic
/// fields (machine/account/tag/model) are distinct values from the caller's own
/// sessions (admin sees all). Machine suggestions exclude ephemeral/dispatch
/// worker machines and soft-deleted rows — searching them by name still works,
/// they're just not suggested. Unknown fields → empty list, never an error.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn search_field_values<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Query(params): Query<FieldValuesParams>,
) -> Result<Json<Vec<String>>, AppError> {
    check_query_len(params.context.as_deref().unwrap_or(""))?;
    check_query_len(params.q.as_deref().unwrap_or(""))?;
    let uid = ctx.owner_filter();
    let Some(def) = cctui_query::resolve(&params.field) else {
        return Ok(Json(vec![]));
    };
    if !def.enum_values.is_empty() {
        let prefix = params.q.unwrap_or_default().to_lowercase();
        return Ok(Json(
            def.enum_values
                .iter()
                .filter(|v| v.to_lowercase().starts_with(&prefix))
                .map(ToString::to_string)
                .collect(),
        ));
    }
    let like = params.q.as_deref().filter(|s| !s.is_empty()).map(ilike_contains);

    let Some((sql, ctx_params)) =
        field_values_sql(def.name, params.context.as_deref().unwrap_or(""))
    else {
        return Ok(Json(vec![]));
    };

    let mut query = sqlx::query_as::<_, (String,)>(sqlx::AssertSqlSafe(sql));
    for p in &ctx_params {
        query = match p {
            SqlParam::Text(s) => query.bind(s.clone()),
            SqlParam::Bool(b) => query.bind(*b),
        };
    }
    let rows: Vec<(String,)> = query.bind(uid).bind(&like).fetch_all(state.pool()).await?;
    Ok(Json(rows.into_iter().map(|(v,)| v).collect()))
}

pub type EndRow = (
    Option<String>,
    Option<String>,
    Option<DateTime<Utc>>,
    Option<serde_json::Value>,
    Option<String>,
    bool,
    Option<String>,
    bool,
    Option<DateTime<Utc>>,
    bool,
    bool,
    Option<String>,
);

pub const END_ROW_SQL: &str = concat!(
    "SELECT end_reason, end_detail, ended_at, todos, permission_mode, \
            pinned, archived_by, tool_guard_bypass_by IS NOT NULL, \
            archived_at, COALESCE(metadata->>'auto_archive' = 'true', false), ",
    crate::auto_archive::still_to_come_sql!(),
    ", ",
    cctui_server_kernel::chosen_mode_sql!("sessions"),
    " FROM sessions WHERE id = $1"
);

#[allow(clippy::too_many_lines)]
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn get_session<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionListItem>, AppError> {
    // Live session — serve straight from the registry.
    {
        let registry = state.registry().read().await;
        if let Some(handle) = registry.get(&session_id) {
            let row: Option<(Option<String>, bool, bool, Option<String>)> =
                sqlx::query_as(concat!(
                    "SELECT permission_mode, tool_guard_bypass_by IS NOT NULL, \
                        COALESCE(metadata->>'auto_archive' = 'true', false), ",
                    cctui_server_kernel::chosen_mode_sql!("sessions"),
                    " FROM sessions WHERE id = $1",
                ))
                .bind(&session_id)
                .fetch_optional(state.pool())
                .await
                .ok()
                .flatten();
            let (permission_mode, tool_guard_bypass, archive_when_done, chosen) =
                row.unwrap_or_default();
            let mut item = live_list_item(handle);
            item.mode_to_give =
                chosen_mode::to_give_elsewhere(chosen.as_deref(), permission_mode.as_deref());
            item.permission_mode = permission_mode;
            item.auto_approve = auto_approve_shown(&state, &item.id).await;
            item.archive_when_done = archive_when_done;
            item.tool_guard_bypass = tool_guard_bypass;
            item.user_actions =
                fetch_user_actions(&state, std::slice::from_ref(&item.id)).await?.remove(&item.id);
            item.latest_outcome = crate::outcome::latest(state.pool(), &item.id).await?;
            (item.next_session_id, item.followup_count) =
                crate::followup::followups_of(state.pool(), &item.id).await?;
            crate::auto_followup::fill_detail(&state, &mut item).await?;
            item.voice_override = crate::session_voice::of(state.pool(), &item.id).await?;
            item.answers_children = answers_children(state.pool(), &item.id).await?;
            return Ok(Json(item));
        }
    }

    // Not live — fall back to the DB so archived/ended sessions still open
    // (read-only). A true 404 now means the session was actually deleted, not
    // just archived (item 6 — kills the spurious "not found or
    // archived" toast on refresh).
    let row: Option<DbSession> =
        crate::store::sessions::fetch_by_id(state.pool(), &session_id).await?;

    let row = row.ok_or_else(|| AppError::not_found("session not found"))?;

    let mut item = db_list_item(row);
    item.auto_approve = auto_approve_shown(&state, &item.id).await;
    let end: Option<EndRow> =
        sqlx::query_as(END_ROW_SQL).bind(&item.id).fetch_optional(state.pool()).await?;
    if let Some((
        end_reason,
        end_detail,
        ended_at,
        todos,
        permission_mode,
        pinned,
        archived_by,
        tool_guard_bypass,
        archived_at,
        archive_when_done,
        still_to_come,
        chosen,
    )) = end
    {
        item.mode_to_give =
            chosen_mode::to_give_elsewhere(chosen.as_deref(), permission_mode.as_deref());
        item.end_reason = end_reason.as_deref().map(SessionEndReason::parse);
        item.end_detail = end_detail;
        item.ended_at = ended_at;
        item.todos = todos.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        item.permission_mode = permission_mode;
        item.pinned = pinned;
        item.archived_by = archived_by.as_deref().and_then(RemoveInitiator::parse);
        item.archived_at = archived_at;
        item.archive_when_done = archive_when_done && item.status != SessionStatus::Archived;
        item.tool_guard_bypass = tool_guard_bypass;
        item.auto_archive_at = crate::auto_archive::stale_archive_due(
            item.status,
            pinned,
            item.last_heartbeat,
            state.config().archive_after_secs,
        )
        .filter(|_| !still_to_come);
    }
    item.user_actions =
        fetch_user_actions(&state, std::slice::from_ref(&item.id)).await?.remove(&item.id);
    item.latest_outcome = crate::outcome::latest(state.pool(), &item.id).await?;
    (item.next_session_id, item.followup_count) =
        crate::followup::followups_of(state.pool(), &item.id).await?;
    crate::auto_followup::fill_detail(&state, &mut item).await?;
    item.voice_override = crate::session_voice::of(state.pool(), &item.id).await?;
    item.answers_children = answers_children(state.pool(), &item.id).await?;
    Ok(Json(item))
}

async fn answers_children(pool: &sqlx::PgPool, id: &str) -> sqlx::Result<bool> {
    Ok(!crate::child_answers::granted(pool, &[id.to_owned()]).await?.is_empty())
}

/// `inline_images=true`: tool result images come back as base64 `source`s
/// instead of blob references, up to
/// [`crate::image_blobs::INLINE_IMAGES_MAX_BYTES`] per page.
#[derive(Debug, Default, serde::Deserialize)]
pub struct InlineImagesQuery {
    #[serde(default)]
    pub inline_images: bool,
}

const fn conversation_sql(order: ConversationOrder) -> &'static str {
    match order {
        ConversationOrder::Desc => {
            "SELECT id, event_type, payload, created_at, turn_id FROM stream_events \
             WHERE session_id = $1 AND ($2::bigint IS NULL OR id < $2) \
               AND ($4::bigint IS NULL OR id > $4) \
             ORDER BY id DESC LIMIT $3"
        }
        ConversationOrder::Asc => {
            "SELECT id, event_type, payload, created_at, turn_id FROM stream_events \
             WHERE session_id = $1 AND ($2::bigint IS NULL OR id < $2) \
               AND ($4::bigint IS NULL OR id > $4) \
             ORDER BY id ASC LIMIT $3"
        }
    }
}

/// `(id, event_type, payload, created_at, turn_id)` — the column list of
/// [`conversation_sql`], in order.
type ConversationRow = (i64, String, serde_json::Value, DateTime<Utc>, Option<uuid::Uuid>);

/// Reads rows until `limit` of them survive [`crate::normalize::for_client`],
/// or the table is exhausted in the paging direction.
///
/// Some stored rows carry
/// nothing renderable (turn bookkeeping, unknown roles); counting the limit
/// against raw rows let them shorten a page, which the client reads as "end of
/// transcript". Callers may rely on it: a page shorter than `limit` has no
/// more rows beyond it.
///
/// Orders by `id` (the BIGSERIAL insert sequence), not `created_at`: `id` is
/// the causal `seq` and a strict total order, so a late-flushed
/// `AskUserQuestion` card+preamble keep their insert position even when their
/// `created_at` ties or lands after the user's answer.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn renderable_rows(
    pool: &sqlx::PgPool,
    session_id: &str,
    adapter_id: &str,
    params: &ConversationQuery,
) -> Result<Vec<RenderableRow>, sqlx::Error> {
    let limit = params.limit.map(|l| l.clamp(1, 10_000));
    let mut before = params.before;
    let mut after = params.after;
    let mut out: Vec<RenderableRow> = Vec::new();
    loop {
        let want = limit.map(|l| l - i64::try_from(out.len()).unwrap_or(i64::MAX));
        let rows: Vec<ConversationRow> = sqlx::query_as(conversation_sql(params.order))
            .bind(session_id)
            .bind(before)
            .bind(want)
            .bind(after)
            .fetch_all(pool)
            .await?;
        let fetched = i64::try_from(rows.len()).unwrap_or(i64::MAX);
        let last_id = rows.last().map(|r| r.0);
        out.extend(rows.into_iter().filter_map(
            |(id, event_type, payload, created_at, turn_id)| {
                crate::normalize::for_client(adapter_id, &event_type, payload)
                    .map(|v| (id, v, created_at, turn_id))
            },
        ));
        let Some(limit) = limit else { return Ok(out) };
        let exhausted = want.is_some_and(|w| fetched < w);
        if exhausted || out.len() >= usize::try_from(limit).unwrap_or(usize::MAX) {
            return Ok(out);
        }
        match params.order {
            ConversationOrder::Desc => before = last_id,
            ConversationOrder::Asc => after = last_id,
        }
    }
}

/// `(message_id, model, input, output, cache_read, cache_creation,
/// gateway_rewrote_body, created_at)` from `session_token_usage`.
type UsageRow = (String, Option<String>, i64, i64, i64, i64, bool, DateTime<Utc>);

/// Turns before a page's first turn read to rebuild the agent streams its
/// cache-bust verdicts are judged against.
const USAGE_LOOKBACK: i64 = 40;

/// Usage rows a conversation page needs: every turn in the time span of the
/// page's `message_ids`, plus the [`USAGE_LOOKBACK`] turns before it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn page_usage_rows(
    pool: &sqlx::PgPool,
    session_id: &str,
    message_ids: &[String],
) -> Result<Vec<UsageRow>, sqlx::Error> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "WITH span AS ( \
             SELECT min(created_at) AS lo, max(created_at) AS hi FROM session_token_usage \
             WHERE session_id = $1 AND message_id = ANY($2)) \
         SELECT u.message_id, u.model, u.input_tokens, u.output_tokens, u.cache_read_tokens, \
                u.cache_creation_tokens, u.gateway_rewrote_body, u.created_at \
         FROM span JOIN session_token_usage u \
           ON u.session_id = $1 AND u.created_at BETWEEN span.lo AND span.hi \
         UNION ALL \
         (SELECT u.message_id, u.model, u.input_tokens, u.output_tokens, u.cache_read_tokens, \
                 u.cache_creation_tokens, u.gateway_rewrote_body, u.created_at \
          FROM span JOIN session_token_usage u \
            ON u.session_id = $1 AND u.created_at < span.lo \
          ORDER BY u.created_at DESC LIMIT $3)",
    )
    .bind(session_id)
    .bind(message_ids)
    .bind(USAGE_LOOKBACK)
    .fetch_all(pool)
    .await
}

/// Per-message token usage for a page's `message_ids`, each turn carrying the
/// cache bust it suffered (if any) against the previous turn of its own agent
/// stream.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn message_usage<S: SessionsContext>(
    state: &S,
    session_id: &str,
    message_ids: &[String],
) -> Result<HashMap<String, cctui_proto::models::TokenUsage>, AppError> {
    let usage_rows = page_usage_rows(state.pool(), session_id, message_ids).await?;
    let wanted: HashSet<&str> = message_ids.iter().map(String::as_str).collect();
    let owned_id = session_id.to_owned();
    let catalog = session_catalogs(state, std::slice::from_ref(&owned_id)).await.remove(session_id);
    let (adapter_id, short_cache) =
        crate::cache_bust::cache_facts(state.pool(), session_id).await?;
    let turns: Vec<crate::cache_bust::Turn> = usage_rows
        .iter()
        .map(|(message_id, model, input, _, cache_read, cache_creation, rewrote, at)| {
            crate::cache_bust::Turn {
                message_id: message_id.clone(),
                model: model.clone(),
                input: *input,
                cache_read: *cache_read,
                cache_creation: *cache_creation,
                created_at: *at,
                gateway_rewrote_body: *rewrote,
                one_hour_cache: crate::cache_bust::one_hour_cache(
                    adapter_id.as_deref(),
                    model.as_deref(),
                    short_cache,
                ),
            }
        })
        .collect();
    let mut busts = crate::cache_bust::compute(&turns, catalog.as_ref());
    Ok(usage_rows
        .into_iter()
        .filter(|row| wanted.contains(row.0.as_str()))
        .map(|(message_id, model, input, output, cache_read, cache_creation, _, _)| {
            let to_u64 = |v: i64| u64::try_from(v).unwrap_or(0);
            let cost = crate::cost::tallies_cost_usd(
                catalog.as_ref(),
                &[(
                    model,
                    crate::cost::TokenUsage::recorded(input, cache_creation, cache_read, output),
                )],
            );
            let cache_bust = busts.remove(&message_id).map(|b| cctui_proto::models::CacheBust {
                lost_tokens: b.lost_tokens,
                lost_usd: b.lost_usd,
                reason: b.reason.as_str().to_owned(),
            });
            (
                message_id,
                cctui_proto::models::TokenUsage {
                    tokens_in: to_u64(input),
                    tokens_out: to_u64(output),
                    cost_usd: cost,
                    cache_read_tokens: to_u64(cache_read),
                    cache_creation_tokens: to_u64(cache_creation),
                    cache_bust,
                },
            )
        })
        .collect())
}

/// `thread=1`: the collated history of the follow-up line instead.
#[derive(Debug, Default, serde::Deserialize)]
pub struct ThreadConversationQuery {
    pub thread: Option<String>,
    /// `next_cursor` of the previous thread page.
    pub cursor: Option<String>,
}

impl ThreadConversationQuery {
    fn thread(&self) -> bool {
        matches!(self.thread.as_deref(), Some("1" | "true"))
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn get_conversation<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Query(params): Query<ConversationQuery>,
    Query(images): Query<InlineImagesQuery>,
    Query(thread): Query<ThreadConversationQuery>,
    req_headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, AppError> {
    if thread.thread() {
        let cursor = crate::followup::thread::parse_cursor(thread.cursor.as_deref())?;
        let reader = crate::followup::thread::Reader::Caller(&ctx);
        let limit = params.limit.unwrap_or(crate::followup::thread::DEFAULT_PAGE);
        let page =
            crate::followup::thread::conversation(&state, reader, &session_id, cursor, limit)
                .await?
                .ok_or_else(|| AppError::not_found("session not found"))?;
        return Ok(crate::http_cache::json_with_etag(&req_headers, &page));
    }
    let adapter: Option<String> =
        crate::store::sessions::adapter_id(state.pool(), &session_id).await?;

    let adapter_id = adapter.as_deref().unwrap_or("claude-code");
    let mut rows = renderable_rows(state.pool(), &session_id, adapter_id, &params).await?;
    if params.order == ConversationOrder::Desc {
        rows.reverse();
    }
    let mut normalized = client_events(&state, &session_id, rows).await?;
    if images.inline_images {
        state
            .inline_client_rows(
                &session_id,
                &mut normalized,
                cctui_server_kernel::blobs_types::INLINE_IMAGES_MAX_BYTES,
            )
            .await?;
    }
    Ok(crate::http_cache::json_with_etag(&req_headers, &normalized))
}

/// `rows` (oldest first) as the conversation route serves them: stamped with
/// `ts`, `seq`, `turn_id`, the scheduled time and the turn's token usage.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn client_events<S: SessionsContext>(
    state: &S,
    session_id: &str,
    rows: Vec<RenderableRow>,
) -> Result<Vec<serde_json::Value>, AppError> {
    let message_ids: Vec<String> = rows
        .iter()
        .filter_map(|(_, v, _, _)| v.get("message_id").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
        .collect();
    let usage_by_message = message_usage(state, session_id, &message_ids).await?;
    let scheduled_turns = if state.config().features.contains(Feature::Scheduling) {
        crate::scheduled_messages::scheduled_turns(state.pool(), session_id).await?
    } else {
        HashMap::new()
    };

    // `ts` in unix millis like the live `AgentEvent`; a legacy payload keeps its own.
    Ok(rows
        .into_iter()
        .map(|(id, mut v, created_at, turn_id)| {
            if let Some(obj) = v.as_object_mut() {
                obj.entry("ts").or_insert_with(|| serde_json::json!(created_at.timestamp_millis()));
                obj.insert("seq".to_owned(), serde_json::json!(id));
                if let Some(turn_id) = turn_id {
                    obj.insert("turn_id".to_owned(), serde_json::json!(turn_id));
                    if let Some(at) = scheduled_turns.get(&turn_id) {
                        obj.insert(
                            "metadata".to_owned(),
                            serde_json::json!({ "scheduled_at": at.to_rfc3339() }),
                        );
                    }
                }
                if let Some(message_id) = obj.get("message_id").and_then(serde_json::Value::as_str)
                    && let Some(usage) = usage_by_message.get(message_id)
                {
                    obj.insert("usage".to_owned(), serde_json::json!(usage));
                }
            }
            v
        })
        .collect())
}

/// Newest renderable rows scanned for the final assistant message; one
/// message never spans more.
const RESULT_SCAN_LIMIT: i64 = 200;

/// A visible assistant line: claude-code rows carry a `message_id` and no
/// `role`, codex rows a `role` of `Assistant` and no `message_id`. Thinking
/// and markers carry a `kind`; user lines carry neither key.
fn is_final_text_candidate(v: &serde_json::Value) -> bool {
    let str_at = |k: &str| v.get(k).and_then(serde_json::Value::as_str);
    str_at("type") == Some("text")
        && str_at("kind").is_none()
        && v.get("meta").and_then(serde_json::Value::as_bool) != Some(true)
        && (str_at("message_id").is_some() || str_at("role") == Some("Assistant"))
}

/// `(message_id, text)` of the last assistant message in `newest_first`:
/// its trailing visible text rows joined in seq order. Rows of the same
/// message that are not visible text (thinking) are skipped; any other row
/// ends the message.
fn final_assistant_text(newest_first: &[RenderableRow]) -> (Option<String>, Option<String>) {
    fn message_id_of(v: &serde_json::Value) -> Option<&str> {
        v.get("message_id").and_then(serde_json::Value::as_str)
    }
    let mut rows =
        newest_first.iter().map(|(_, v, _, _)| v).skip_while(|v| !is_final_text_candidate(v));
    let Some(anchor) = rows.next() else {
        return (None, None);
    };
    let message_id = message_id_of(anchor).map(str::to_owned);
    let mut parts: Vec<&str> = vec![anchor["content"].as_str().unwrap_or_default()];
    for v in rows {
        let same_message = message_id.is_some() && message_id_of(v) == message_id.as_deref();
        if is_final_text_candidate(v) && message_id_of(v) == message_id.as_deref() {
            parts.push(v["content"].as_str().unwrap_or_default());
        } else if !same_message {
            break;
        }
    }
    parts.reverse();
    (message_id, Some(parts.join("\n\n")))
}

use crate::results::ResultRow;

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn get_result<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionResult>, AppError> {
    let row: Option<ResultRow> = sqlx::query_as(concat!(
        "SELECT adapter_id, end_reason, ended_at, status, tempo, agent_state, activity, \
                soft_limit_reason, ",
        crate::results::turn_outcome_column!(),
        " FROM sessions WHERE id = $1",
    ))
    .bind(&session_id)
    .fetch_optional(state.pool())
    .await?;
    let Some(row) = row else {
        return unregistered_dispatch_result(state.pool(), &session_id)
            .await?
            .map(Json)
            .ok_or_else(|| AppError::not_found("session not found"));
    };
    let params = ConversationQuery { limit: Some(RESULT_SCAN_LIMIT), ..Default::default() };
    let rows = renderable_rows(
        state.pool(),
        &session_id,
        row.adapter_id.as_deref().unwrap_or("claude-code"),
        &params,
    )
    .await?;
    let (message_id, final_assistant_text) = final_assistant_text(&rows);
    let token_usage =
        message_usage(&state, &session_id, message_id.as_slice()).await?.into_values().next();
    Ok(Json(SessionResult {
        done: row.done(),
        end_reason: row.end_reason,
        final_assistant_text,
        message_id,
        token_usage,
        queued: false,
        queue_position: None,
    }))
}

/// The result of a dispatch without a session row: held in its dispatcher's
/// queue, or over because it was refused or its worker never registered. One
/// that may still register has none yet.
///
/// The route guard has checked who dispatched it. A queue position counts the
/// same dispatcher and profile's queued records.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn unregistered_dispatch_result(
    pool: &sqlx::PgPool,
    session_id: &str,
) -> Result<Option<SessionResult>, sqlx::Error> {
    Ok(crate::results::unregistered_result(pool, session_id, None)
        .await?
        .filter(|result| result.queued || result.done))
}

#[derive(Debug, Default, Deserialize)]
pub struct ConversationSearchParams {
    #[serde(default)]
    pub q: String,
    pub limit: Option<i64>,
}

/// Hits past this are dropped and the response reports `truncated`.
const CONV_SEARCH_MAX_HITS: usize = 500;

/// Rows the indexed scan reads before stopping. Higher than the hit cap
/// because a scanned row may normalise to nothing renderable or be dropped by
/// a `role`/`tool`/`pinned` clause, none of which SQL can decide.
const CONV_SEARCH_SCAN_CAP: i64 = 20_000;

/// Collects the property clauses of a find-in-conversation query. The bar
/// composes them as one conjunction, so nesting them by hand collapses into it;
/// free text keeps its structure, see [`ConvText`].
///
/// `-role:x` / `role!:x` parse as a `Not` around the leaf (the parser never
/// emits `FilterOp::Ne`), so the wrapper is what carries negation down here.
fn flatten_conv_query(
    node: &cctui_query::Node,
    negated: bool,
    out: &mut Vec<(bool, cctui_query::Filter)>,
) {
    use cctui_query::Node;
    match node {
        Node::Empty | Node::Text { .. } => {}
        Node::Filter { filter } => out.push((negated, filter.clone())),
        Node::Not { child } => flatten_conv_query(child, !negated, out),
        Node::And { children } | Node::Or { children } => {
            for c in children {
                flatten_conv_query(c, negated, out);
            }
        }
    }
}

/// The free text of a find-in-conversation query: its terms, and the condition
/// on one event's chunks they stand in, with term `n` bound as `$n+2`.
pub struct ConvText {
    terms: Terms,
    clause: Option<String>,
}

impl ConvText {
    #[must_use]
    pub fn of(root: &cctui_query::Node) -> Self {
        let mut terms = Vec::new();
        let clause = conv_text_clause(root, &mut terms);
        Self { terms: Terms::of(&terms), clause }
    }

    /// The statement for one window of events, see [`conv_search_sql`].
    #[must_use]
    pub fn sql(&self) -> String {
        conv_search_sql(self.terms.len(), self.clause.as_deref())
    }
}

fn conv_text_probe(term: usize) -> String {
    format!(
        "EXISTS (SELECT 1 FROM search_chunks c \
         WHERE c.event_id = e.id AND c.body ILIKE ${})",
        term + 2
    )
}

fn has_filter(node: &cctui_query::Node) -> bool {
    use cctui_query::Node;
    match node {
        Node::Empty | Node::Text { .. } => false,
        Node::Filter { .. } => true,
        Node::Not { child } => has_filter(child),
        Node::And { children } | Node::Or { children } => children.iter().any(has_filter),
    }
}

/// An `OR` that names a property is read as `AND`: those are decided on the
/// normalised payload, after SQL chose the rows.
fn conv_text_clause(node: &cctui_query::Node, terms: &mut Vec<String>) -> Option<String> {
    use cctui_query::Node;
    match node {
        Node::Empty | Node::Filter { .. } => None,
        Node::Text { value, .. } => {
            // [`Terms`] drops what folds to nothing, which would shift the binds.
            if cctui_server_kernel::search_text::fold(value).is_empty() {
                return None;
            }
            terms.push(value.clone());
            Some(conv_text_probe(terms.len() - 1))
        }
        Node::Not { child } => conv_text_clause(child, terms).map(|c| format!("NOT ({c})")),
        Node::And { children } | Node::Or { children } => {
            let either = matches!(node, Node::Or { .. }) && !has_filter(node);
            let parts: Vec<String> =
                children.iter().filter_map(|c| conv_text_clause(c, terms)).collect();
            match parts.len() {
                0 | 1 => parts.into_iter().next(),
                _ if either => Some(format!("({})", parts.join(" OR "))),
                _ => Some(parts.join(" AND ")),
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ConvSearchFilters {
    pub roles: Vec<String>,
    pub not_roles: Vec<String>,
    pub tools: Vec<String>,
    pub not_tools: Vec<String>,
    pub pinned: Option<bool>,
    pub after: Option<DateTime<Utc>>,
    pub before: Option<DateTime<Utc>>,
}

/// A bare `YYYY-MM-DD` means that day's UTC midnight; a full RFC 3339 stamp is
/// taken as given.
fn parse_conv_bound(v: &str) -> Option<DateTime<Utc>> {
    let v = v.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(v) {
        return Some(dt.with_timezone(&Utc));
    }
    let day = chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").ok()?;
    Some(DateTime::from_naive_utc_and_offset(day.and_hms_opt(0, 0, 0)?, Utc))
}

/// `tool:mcp__github__*` matches by prefix; anything else is exact, both
/// case-insensitively.
fn tool_matches(pattern: &str, tool: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        return tool.to_lowercase().starts_with(&prefix.to_lowercase());
    }
    tool.eq_ignore_ascii_case(pattern)
}

pub fn conv_filters(filters: &[(bool, cctui_query::Filter)]) -> ConvSearchFilters {
    let mut out = ConvSearchFilters::default();
    for (negated, f) in filters {
        let negated = *negated;
        match f.field.as_str() {
            "role" => {
                let bucket = if negated { &mut out.not_roles } else { &mut out.roles };
                bucket.extend(f.values.iter().map(|v| v.to_lowercase()));
            }
            "tool" => {
                let bucket = if negated { &mut out.not_tools } else { &mut out.tools };
                bucket.extend(f.values.iter().cloned());
            }
            "pinned" => {
                let want = f.values.first().is_none_or(|v| v.eq_ignore_ascii_case("true"));
                out.pinned = Some(want != negated);
            }
            "after" => out.after = f.values.first().map(String::as_str).and_then(parse_conv_bound),
            "before" => {
                out.before = f.values.first().map(String::as_str).and_then(parse_conv_bound);
            }
            _ => {}
        }
    }
    out
}

impl ConvSearchFilters {
    fn accepts(&self, role: &str, tool: Option<&str>, seq: i64, pinned: &HashSet<i64>) -> bool {
        if role.is_empty() {
            return false;
        }
        if !self.roles.is_empty() && !self.roles.iter().any(|r| r.as_str() == role) {
            return false;
        }
        if self.not_roles.iter().any(|r| r.as_str() == role) {
            return false;
        }
        if !self.tools.is_empty()
            && !tool.is_some_and(|t| self.tools.iter().any(|p| tool_matches(p, t)))
        {
            return false;
        }
        if self.not_tools.iter().any(|p| tool.is_some_and(|t| tool_matches(p, t))) {
            return false;
        }
        if let Some(want) = self.pinned
            && pinned.contains(&seq) != want
        {
            return false;
        }
        true
    }
}

/// `(id, event_type, payload, created_at)`.
pub type ConvSearchRow = (i64, String, serde_json::Value, DateTime<Utc>);

/// `$1` the session id, `$2…$n+1` the folded ILIKE patterns that `clause`
/// combines, each looked for in any chunk of one and the same event — then
/// `after`, `before` and the row cap; last, the event-id window `(lo, hi]`.
///
/// Every pattern is a correlated probe of the event's own chunks, so a window
/// costs a primary-key lookup per event in it, never a trigram scan of the
/// whole session.
#[allow(clippy::too_long_first_doc_paragraph)]
#[must_use]
fn conv_search_sql(n_patterns: usize, clause: Option<&str>) -> String {
    let (a, b, l) = (n_patterns + 2, n_patterns + 3, n_patterns + 4);
    let (lo, hi) = (l + 1, l + 2);
    let text_where = clause.unwrap_or("TRUE");
    format!(
        "SELECT e.id, e.event_type, e.payload, e.created_at \
         FROM stream_events e \
         WHERE e.session_id = $1 AND e.id > ${lo} AND e.id <= ${hi} AND ({text_where}) \
           AND (${a}::timestamptz IS NULL OR e.created_at >= ${a}) \
           AND (${b}::timestamptz IS NULL OR e.created_at < ${b}) \
         ORDER BY e.id ASC LIMIT ${l}"
    )
}

/// How the conversation scan walks a session: `window` events per statement,
/// and no new window once `budget` has passed.
#[derive(Debug, Clone, Copy)]
pub struct ConvScanLimits {
    pub window: i64,
    pub budget: std::time::Duration,
}

impl ConvScanLimits {
    pub const DEFAULT: Self = Self { window: 2_000, budget: SEARCH_BUDGET };
}

/// The rows a conversation scan found, oldest first; `partial` when time ran
/// out before the newest window was searched.
pub struct ConvScan {
    pub rows: Vec<ConvSearchRow>,
    pub partial: bool,
}

/// The highest id and the size of the next window of at most `size` session
/// events past `after`.
async fn conv_window(
    conn: &mut sqlx::PgConnection,
    session_id: &str,
    after: i64,
    size: i64,
) -> Result<(Option<i64>, i64), sqlx::Error> {
    sqlx::query_as(
        "SELECT max(id), count(*) FROM (SELECT id FROM stream_events \
         WHERE session_id = $1 AND id > $2 ORDER BY id LIMIT $3) w",
    )
    .bind(session_id)
    .bind(after)
    .bind(size)
    .fetch_one(conn)
    .await
}

/// The candidate rows of a conversation search, scanned in event-id windows
/// under [`SEARCH_STATEMENT_LIMIT`] each, so a timeout or the budget ends the
/// scan with the hits found so far instead of none.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn conv_search_rows(
    pool: &sqlx::PgPool,
    session_id: &str,
    text: &ConvText,
    filters: &ConvSearchFilters,
    limits: ConvScanLimits,
) -> Result<ConvScan, sqlx::Error> {
    let deadline = std::time::Instant::now() + limits.budget;
    let mut tx = pool.begin().await?;
    statement_timeout(&mut tx, SEARCH_STATEMENT_LIMIT).await?;
    let sql = text.sql();
    let mut rows: Vec<ConvSearchRow> = Vec::new();
    let mut after = 0_i64;
    loop {
        let (hi, seen) = match conv_window(&mut tx, session_id, after, limits.window).await {
            Ok((Some(hi), seen)) => (hi, seen),
            Ok((None, _)) => return Ok(ConvScan { rows, partial: false }),
            Err(e) if is_statement_timeout(&e) => return Ok(ConvScan { rows, partial: true }),
            Err(e) => return Err(e),
        };
        let cap = CONV_SEARCH_SCAN_CAP - i64::try_from(rows.len()).unwrap_or(i64::MAX);
        let mut query =
            sqlx::query_as::<_, ConvSearchRow>(sqlx::AssertSqlSafe(sql.clone())).bind(session_id);
        for t in &text.terms.folded {
            query = query.bind(ilike_contains(t));
        }
        query = query.bind(filters.after).bind(filters.before).bind(cap);
        match query.bind(after).bind(hi).fetch_all(&mut *tx).await {
            Ok(found) => rows.extend(found),
            Err(e) if is_statement_timeout(&e) => return Ok(ConvScan { rows, partial: true }),
            Err(e) => return Err(e),
        }
        let full = i64::try_from(rows.len()).unwrap_or(i64::MAX) >= CONV_SEARCH_SCAN_CAP;
        if full || seen < limits.window {
            return Ok(ConvScan { rows, partial: false });
        }
        if std::time::Instant::now() >= deadline {
            return Ok(ConvScan { rows, partial: true });
        }
        after = hi;
    }
}

/// `GET /sessions/{id}/search?q=…&limit=…`: the hit list for a find-in-
/// conversation bar, oldest → newest.
///
/// Free text, folded like the rendered transcript, matches one event's search
/// chunks: every term, unless `or` or `not` says otherwise;
/// `role`/`type`/`tool`/`pinned` are decided on the normalised client payload
/// so the roles match the webui's `MsgCategory`.
#[allow(clippy::too_many_lines)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn search_conversation<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Query(params): Query<ConversationSearchParams>,
) -> Result<Json<cctui_proto::api::ConversationSearchResponse>, AppError> {
    check_query_len(&params.q)?;
    let root = cctui_query::parse(&straighten_phrase_quotes(params.q.trim()));
    let max_hits = params
        .limit
        .map_or(CONV_SEARCH_MAX_HITS, |l| usize::try_from(l.max(1)).unwrap_or(CONV_SEARCH_MAX_HITS))
        .min(CONV_SEARCH_MAX_HITS);
    if root.is_empty() {
        return Ok(Json(cctui_proto::api::ConversationSearchResponse {
            hits: Vec::new(),
            total: 0,
            truncated: false,
            partial: false,
            tools: Vec::new(),
        }));
    }

    let mut raw_filters = Vec::new();
    flatten_conv_query(&root, false, &mut raw_filters);
    let filters = conv_filters(&raw_filters);
    let text = ConvText::of(&root);
    let needles = text.terms.needles();

    let ConvScan { rows, partial } =
        conv_search_rows(state.pool(), &session_id, &text, &filters, ConvScanLimits::DEFAULT)
            .await?;
    let scanned = i64::try_from(rows.len()).unwrap_or(i64::MAX);

    let pinned: HashSet<i64> = if filters.pinned.is_some() {
        sqlx::query_scalar::<_, i64>(
            "SELECT seq FROM session_message_pins WHERE user_id = $1 AND session_id = $2",
        )
        .bind(ctx.user_id)
        .bind(&session_id)
        .fetch_all(state.pool())
        .await?
        .into_iter()
        .collect()
    } else {
        HashSet::new()
    };

    let adapter = crate::store::sessions::adapter_id(state.pool(), &session_id).await?;
    let adapter_id = adapter.as_deref().unwrap_or("claude-code");

    let mut hits: Vec<cctui_proto::api::ConversationHit> = Vec::new();
    let mut truncated = partial || scanned >= CONV_SEARCH_SCAN_CAP;
    let mut tools: Vec<String> = Vec::new();
    for (id, event_type, payload, created_at) in rows {
        let Some(client) = crate::normalize::for_client(adapter_id, &event_type, payload) else {
            continue;
        };
        let (role, tool) = crate::normalize::client_category(&client);
        if !filters.accepts(role, tool.as_deref(), id, &pinned) {
            continue;
        }
        if let Some(t) = &tool
            && !tools.contains(t)
        {
            tools.push(t.clone());
        }
        if hits.len() >= max_hits {
            truncated = true;
            break;
        }
        hits.push(cctui_proto::api::ConversationHit {
            seq: id,
            ts: created_at.timestamp_millis(),
            role: role.to_owned(),
            tool,
            snippet: make_snippet(
                &cctui_server_kernel::search_text::client_text(&client),
                &needles,
            ),
        });
    }
    let total = u32::try_from(hits.len()).unwrap_or(u32::MAX);
    Ok(Json(cctui_proto::api::ConversationSearchResponse {
        hits,
        total,
        truncated,
        partial,
        tools,
    }))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn send_message<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(session_id): Path<String>,
    Json(req): Json<MessageRequest>,
) -> Result<(StatusCode, Json<cctui_proto::api::SpawnResponse>), AppError> {
    let kind = kind.map(|Extension(kind)| kind);
    let client = kind.as_ref().and_then(crate::auth::KeyKind::client);
    if let Some(key) = client {
        // It would be sent after the key has ended.
        if req.deliver_at.is_some() {
            return Err(AppError::bad_request("a client key may not set \"deliver_at\""));
        }
        crate::client_scope::may_message(&state, &session_id, &req.content).await?;
        tracing::info!(%session_id, key_id = %key.key_id, label = ?key.label, "message of a client key");
    }
    if client.is_none() {
        client_purge::touched(state.pool(), &session_id).await;
    }
    if let Some(raw) = req.deliver_at.as_deref() {
        if !state.config().features.contains(Feature::Scheduling) {
            return Err(AppError::bad_request(SCHEDULING_OFF));
        }
        return crate::routes::scheduled_messages::schedule(
            &state,
            &ctx,
            &session_id,
            &req.content,
            raw,
        )
        .await;
    }
    crate::followup_op::refuse_while_pending(state.pool(), &session_id).await?;
    authorize_reply(&state, &ctx, &session_id).await?;
    let command_id = req.turn_id.map_or_else(uuid::Uuid::new_v4, |turn_id| {
        crate::turn_dedupe::repeatable_id(&session_id, &turn_id.to_string())
    });
    let mut reserved = None;
    if let Some(turn_id) = req.turn_id {
        use crate::turn_dedupe::Claim;
        let pool = state.pool();
        match crate::turn_dedupe::claim_for(pool, &session_id, turn_id, command_id).await {
            Ok(Claim::Granted { token }) => reserved = Some((turn_id, token)),
            Ok(Claim::AlreadyDispatched { command_id }) => {
                return Ok(crate::ws::dispatched(command_id));
            }
            Ok(Claim::InFlight) => {
                return Err(AppError::conflict("that message is still being delivered"));
            }
            // A guard against a second copy must not cost the message itself.
            Err(e) => tracing::warn!(%e, %session_id, "claiming the turn failed"),
        }
    }
    // A program speaks for the person who made its key: nothing is held back.
    let person = kind.as_ref().is_none_or(|kind| kind.is_human() || kind.client().is_some());
    if kind.as_ref().is_some_and(crate::auth::KeyKind::is_human) {
        let key = req.turn_id.unwrap_or(command_id).to_string();
        crate::lending::heard(&state, &ctx, &session_id, &req.content, req.typed, true, &key).await;
    } else if person {
        crate::lending::others_speak(state.bus(), &session_id, Some(command_id));
    }
    let sent = async {
        if client.is_some() {
            client_purge::record(state.pool(), &session_id, command_id, &req.content).await?;
        }
        crate::client_purge::refuse_while_deleting(state.pool(), &session_id).await?;
        let from = Sender { person, may_revive: client.is_none() };
        Box::pin(send_reply(&state, &ctx, &session_id, req, from, command_id)).await
    }
    .await;
    if client.is_some() && sent.is_err() {
        client_purge::unsent(state.pool(), &session_id, command_id).await;
    }
    if let Some((turn_id, token)) = reserved {
        let pool = state.pool();
        let settled = if matches!(sent, Ok(None)) {
            crate::turn_dedupe::confirm(pool, &session_id, turn_id, token, command_id).await
        } else {
            crate::turn_dedupe::release(pool, &session_id, turn_id, token).await
        };
        if let Err(e) = settled {
            tracing::warn!(%e, %session_id, "settling the turn failed");
        }
    }
    Ok(sent?.map_or_else(
        || crate::ws::dispatched(command_id),
        |elsewhere| (StatusCode::ACCEPTED, Json(elsewhere)),
    ))
}

struct Sender {
    /// Whether the words are somebody's own.
    person: bool,
    /// Whether it may archive the session, and so take it out of the archive.
    may_revive: bool,
}

/// Hands a message to the session's daemon under `command_id`. `Some` when it
/// went elsewhere: into a follow-up, or on hold.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
async fn send_reply<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
    req: MessageRequest,
    Sender { person, may_revive }: Sender,
    command_id: uuid::Uuid,
) -> Result<Option<cctui_proto::api::SpawnResponse>, AppError> {
    let turn_key = req.turn_id.map(|t| t.to_string());
    if let Some(followed) = crate::auto_followup::route(
        state,
        Some(ctx),
        session_id,
        req.followup,
        &req.content,
        turn_key.as_deref(),
    )
    .await?
    {
        return Ok(Some(crate::auto_followup::spawn_response(&followed)));
    }
    if !person && let Some(held) = held_cold(state, session_id, &req.content).await {
        return Ok(Some(held));
    }
    let revived = crate::revival::take_back(state, session_id, may_revive).await?;
    let (content, taken) = if person {
        crate::cold_hold::fold(state, session_id, req.content).await
    } else {
        (req.content, crate::cold_hold::Taken::default())
    };
    // A program with a key of its own has said so above.
    if !person || taken.brings_others() {
        let theirs = (!person).then_some(command_id);
        crate::lending::others_speak(state.bus(), session_id, theirs);
    }
    // Carry re-minted gateway env so a reply-driven cold-resume revives the
    // worker with a fresh valid token rather than empty env.
    let env = state.resume_env_for_session(session_id).await;
    let dispatch = crate::ws::send_tracked(
        state,
        session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Reply {
            local_id: session_id.to_owned(),
            recover_auth: crate::auto_resume::should_recover_gateway_auth(state, session_id).await,
            text: content,
            ask_picks: None,
            env,
            command_id: Some(command_id),
            turn_id: req.turn_id,
            prompt_id: None,
        },
    )
    .await;
    crate::cold_hold::folded(state, taken, dispatch.is_ok()).await;
    crate::revival::settle(state, session_id, revived, ctx.user_id, dispatch.is_ok()).await;
    if let Err(err) = dispatch {
        use crate::bus::BusError;
        let status = match err {
            BusError::NotFound => StatusCode::NOT_FOUND,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        tracing::warn!(%session_id, %err, "message dispatch failed");
        return Err(AppError::new(status, err.to_string()));
    }
    Ok(None)
}

/// The answer to a key that is no person's, when its message was held.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn held_cold<S: SessionsContext>(
    state: &S,
    session_id: &str,
    text: &str,
) -> Option<cctui_proto::api::SpawnResponse> {
    let message = cctui_server_kernel::sessions_types::Incoming {
        target: session_id,
        sender: None,
        source: "api",
        text,
        ask: true,
    };
    let held = crate::cold_hold::hold_or_deliver(state, &message).await?;
    Some(cctui_proto::api::SpawnResponse {
        command_id: held.id,
        status: "held_cold".into(),
        account: None,
        session_id: None,
    })
}

pub const SCHEDULING_OFF: &str =
    "scheduled sending is turned off on this server: send without deliver_at";

pub const TRANSCRIPT_SEARCH_OFF: &str =
    "transcript search is turned off on this server: list sessions with an empty query";

/// A draft has no worker to wake.
#[must_use]
pub fn reply_wakes_worker(status: &str, tempo: Option<&str>) -> bool {
    matches!(tempo, Some("hibernated" | "dead"))
        || matches!(
            SessionRowStatus::parse(status),
            Some(SessionRowStatus::Ended | SessionRowStatus::Failed | SessionRowStatus::Archived)
        )
}

/// A reply that wakes the worker is a launch and gated like a resume.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn authorize_reply<S: SessionsContext>(
    state: &S,
    ctx: &AuthContext,
    session_id: &str,
) -> Result<(), AppError> {
    let row: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT status, tempo FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(state.pool())
            .await?;
    match row {
        Some((status, tempo)) if reply_wakes_worker(&status, tempo.as_deref()) => {
            crate::routes::spawn::authorize_session_launch(state, ctx, session_id).await
        }
        _ => Ok(()),
    }
}

/// Store a user-chosen name and pin it against agent titles. `None` when the
/// session does not exist, else the name it had before.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn store_rename(
    pool: &sqlx::PgPool,
    session_id: &str,
    name: &str,
) -> Result<Option<Option<String>>, sqlx::Error> {
    sqlx::query_scalar(
        "WITH prior AS (SELECT session_name FROM sessions WHERE id = $1) \
         UPDATE sessions SET session_name = $2, \
            metadata = COALESCE(metadata, '{}'::jsonb) || jsonb_build_object('name_source', 'user') \
         WHERE id = $1 \
         RETURNING (SELECT session_name FROM prior)",
    )
    .bind(session_id)
    .bind(name)
    .fetch_optional(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn rename_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(req): Json<RenameRequest>,
) -> Result<StatusCode, AppError> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(AppError::bad_request("name must not be empty"));
    }
    // Persist immediately so the UI reflects the rename without waiting for
    // the daemon round-trip. The daemon write-through (below) keeps the
    // on-disk state.json in sync so the next status poll doesn't revert it.
    let previous = store_rename(state.pool(), &session_id, name).await?;
    if let Some(previous) = previous
        && previous.as_deref() != Some(name)
    {
        events::record(
            &state,
            Event::new(kind::SESSION_RENAMED, Actor::User(ctx.user_id))
                .session(&session_id)
                .detail(serde_json::json!({ "from": previous, "to": name, "session_name": name })),
        );
    }
    // Best-effort propagation to the owning daemon's adapter.
    let _ = crate::bus::dispatch(
        &state,
        &session_id,
        cctui_proto::adapter::AdapterCommand::Rename {
            local_id: session_id.clone(),
            name: name.to_owned(),
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /sessions/{id}/seen`: mark this session's messages seen for
/// the calling user by upserting the read high-water mark to `now()`. `GREATEST`
/// keeps it monotonic so a stale/out-of-order call can never rewind the cursor.
///
/// Owner-scoped by the `sess_write` route guard.
#[allow(clippy::too_long_first_doc_paragraph)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn mark_seen<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    sqlx::query(
        "INSERT INTO session_reads (user_id, session_id, last_seen_at) \
         VALUES ($1, $2, now()) \
         ON CONFLICT (user_id, session_id) \
         DO UPDATE SET last_seen_at = GREATEST(session_reads.last_seen_at, EXCLUDED.last_seen_at)",
    )
    .bind(ctx.user_id)
    .bind(&session_id)
    .execute(state.pool())
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /sessions/{id}/kill`. `503`, with the row left as it is, when the
/// machine could not be told and the session may still run there.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn kill_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    // Recorded before dispatch so the recovery reaper cannot revive the same
    // failed turn while the native worker is stopping. Told once it is true.
    let event = Event::new(kind::SESSION_KILLED, Actor::User(ctx.user_id)).session(&session_id);
    let recorded = cctui_server_kernel::events::insert(state.pool(), state.pool(), event).await;
    if let Err(err) = &recorded {
        tracing::warn!(%err, session_id = %session_id, "lifecycle event insert failed");
    }

    // The running worker is killed by its daemon, or with its pod.
    let delivered = crate::bus::dispatch(
        &state,
        &session_id,
        cctui_proto::adapter::AdapterCommand::Kill { local_id: session_id.clone(), signal: None },
    )
    .await;
    if let Err(err) = delivered
        && !state.cancel_dispatched_workload(&session_id).await
        && left_running(state.pool(), &session_id, &err).await?
    {
        tracing::warn!(%session_id, %err, "kill dispatch failed");
        // It was not killed: the event would also keep it from resuming itself.
        if let Ok(event) = recorded {
            sqlx::query("DELETE FROM events WHERE id = $1")
                .bind(event.id)
                .execute(state.pool())
                .await?;
        }
        return Err(crate::ws::undelivered(&err, "kill"));
    }
    if let Ok(event) = recorded {
        state.bus().publish_server(cctui_proto::ws::ServerEvent::Event { event });
    }
    // Kill drops the in-memory handle and marks the DB row inactive. The
    // session isn't archived — later activity can revive it.
    crate::store::sessions::set_inactive(state.pool(), &session_id, false).await?;
    {
        let mut registry = state.registry().write().await;
        registry.deregister(&session_id);
    }
    crate::guard_step::forget(&session_id);
    state.bus().deregister_session_stream(&session_id);
    tracing::info!(session_id = %session_id, "session killed");
    Ok(StatusCode::NO_CONTENT)
}

/// Whether a kill that failed with `err` may leave the session running.
///
/// One that has ended or never started has nothing to stop. One the server ended
/// itself, for a machine out of reach, may well be at work there. A revoked
/// machine never comes back to be told.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn left_running(
    pool: &sqlx::PgPool,
    session_id: &str,
    err: &crate::bus::BusError,
) -> Result<bool, sqlx::Error> {
    use crate::bus::BusError::{NoAdapter, NoMachine, NotFound};
    if matches!(err, NotFound | NoAdapter | NoMachine) {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM sessions \
                         WHERE id = $1 AND status NOT IN ('queued', 'draft') \
                           AND (ended_at IS NULL \
                                OR end_reason IN ('daemon_lost', 'machine_offline')) \
                           AND NOT EXISTS (SELECT 1 FROM machines m \
                                            WHERE m.id = sessions.machine_uuid \
                                              AND m.revoked_at IS NOT NULL \
                                              AND m.kind <> 'dispatch'))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await
}

/// Stop the in-flight turn of `session_id` without tearing the session down,
/// for the interrupt route and the live voice loop alike.
///
/// Dispatches `Interrupt`, NOT a kill: the claude adapter injects an ESC
/// keystroke into the worker PTY, the codex adapter sends `turn/interrupt`
/// without terminating, so the DB row stays active and in the registry.
/// Mints a `command_id` the adapter echoes back in its `CommandResult`, so
/// the caller can learn whether the agent actually accepted the interrupt.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn dispatch_interrupt<S: SessionsContext>(
    state: &S,
    session_id: &str,
    actor: Actor,
) -> Result<uuid::Uuid, AppError> {
    let command_id = uuid::Uuid::new_v4();
    // Recorded before dispatch so the recovery reaper cannot revive the same
    // failed turn while the native worker is stopping.
    if let Err(err) = events::record_now(
        state,
        Event::new(kind::SESSION_INTERRUPTED, actor)
            .session(session_id)
            .detail(serde_json::json!({ "command_id": command_id })),
    )
    .await
    {
        tracing::warn!(%err, session_id = %session_id, "lifecycle event insert failed");
    }
    let dispatch = crate::ws::send_tracked(
        state,
        session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Interrupt {
            local_id: session_id.to_owned(),
            command_id: Some(command_id),
        },
    )
    .await;
    if let Err(err) = dispatch {
        state.pending_commands().remove(&command_id);
        tracing::warn!(%session_id, %err, "interrupt dispatch failed");
        return Err(crate::ws::undelivered(&err, "interrupt"));
    }
    tracing::info!(session_id = %session_id, %command_id, "session interrupted");
    Ok(command_id)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn interrupt_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(session_id): Path<String>,
) -> Result<(StatusCode, Json<cctui_proto::api::SpawnResponse>), AppError> {
    if kind.as_ref().is_some_and(|kind| kind.is_human()) {
        // Before anything that can fail: "stop" must reach a lent app's hands.
        crate::lending::end(&state, &ctx, &session_id, None).await;
    }
    let actor = Actor::of(&ctx, kind.as_deref());
    let command_id = dispatch_interrupt(&state, &session_id, actor).await?;
    Ok(crate::ws::dispatched(command_id))
}

/// Body of `POST /sessions/{id}/switch-account`. `account` is an
/// `accounts.name`, an identity UUID, or a credential UUID — a credential UUID
/// also names which per-family binding is rebound; the other forms use
/// `family` (`anthropic` | `openai` | `fireworks`), defaulting to the harness's
/// family.
#[allow(clippy::too_long_first_doc_paragraph)]
#[derive(Deserialize)]
pub struct SwitchAccountRequest {
    pub account: String,
    #[serde(default)]
    pub family: Option<String>,
}

/// `POST /api/v1/sessions/{id}/switch-account` — rebind one of a session's
/// per-family credential bindings to another account, picked as
/// [`switch_account_pools`] allows.
///
/// A worker carries one opaque gateway token per provider family
/// (`ANTHROPIC_AUTH_TOKEN` / `OPENAI_API_KEY`); the gateway resolves each per
/// request via `session_tokens`. Switching is a pure server-side rebind of the
/// token row in the target's family — same env tokens, no restart, and the
/// other family's binding survives (Codex spawns keep their account when the
/// Claude side moves). 409 when the session has no binding in the target's
/// family. Success clears the soft-limit block (`SoftLimitCleared`).
#[allow(clippy::too_many_lines)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn switch_account<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(req): Json<SwitchAccountRequest>,
) -> Result<StatusCode, AppError> {
    use cctui_server_kernel::accounts_types::Family;

    let meta: Option<(uuid::Uuid, Option<String>)> = sqlx::query_as(
        "SELECT a.user_id, s.adapter_id \
         FROM session_tokens t \
         JOIN account_providers a ON a.id = t.account_id \
         LEFT JOIN sessions s ON s.id = t.session_id \
         WHERE t.session_id = $1 AND t.revoked_at IS NULL \
         LIMIT 1",
    )
    .bind(&session_id)
    .fetch_optional(state.pool())
    .await?;
    let Some((bound_account_owner, adapter_id)) = meta else {
        return Err(AppError::not_found("session has no active gateway account binding to switch"));
    };
    // The user the session runs for, not the bound account's owner: on a shared
    // account the two differ, and resolving the target against the owner lets a
    // grantee move their session onto accounts of the sharer's that were never
    // shared.
    let runs_for = state.acting_user(&session_id, None).await.unwrap_or(bound_account_owner);
    let default_family = match req.family.as_deref().map(str::trim) {
        None | Some("") => {
            let adapter = adapter_id.as_deref().unwrap_or("claude-code");
            Family::try_from_adapter(adapter).ok_or_else(|| {
                AppError::bad_request(format!(
                    "adapter {adapter:?} has no provider family; name one"
                ))
            })?
        }
        Some(label) => match Family::from_label(label) {
            Some(f) => f,
            None => {
                return Err(AppError::bad_request(
                    "family must be `anthropic`, `openai` or `fireworks`",
                ));
            }
        },
    };

    let mut target = None;
    for (user, takes_over) in switch_account_pools(&ctx, runs_for) {
        if let Some(found) =
            resolve_switch_target(state.pool(), req.account.trim(), user, default_family).await?
        {
            target = Some((found, user, takes_over));
            break;
        }
    }
    let Some(((target_id, target_family), bind_to, takeover)) = target else {
        return Err(AppError::not_found(format!(
            "{} account {} is not available to this session",
            default_family.label(),
            req.account.trim()
        )));
    };

    let current: Option<(uuid::Uuid,)> = sqlx::query_as(
        "SELECT ap.id \
         FROM session_tokens t JOIN account_providers ap ON ap.id = t.account_id \
         WHERE t.session_id = $1 AND t.revoked_at IS NULL AND ap.family = $2 \
         ORDER BY t.created_at DESC LIMIT 1",
    )
    .bind(&session_id)
    .bind(&target_family)
    .fetch_optional(state.pool())
    .await?;
    let Some((current_account_id,)) = current else {
        return Err(AppError::conflict(format!(
            "session has no {target_family} binding; cross-provider switching is not supported"
        )));
    };

    if target_id == current_account_id {
        return Err(AppError::conflict(format!(
            "the {target_family} binding is already on that account"
        )));
    }

    // Repoint only this family's row: touching the other family's would hand
    // e.g. the worker's OPENAI_API_KEY an anthropic credential. The row acts for
    // the user the target was found through, so the gateway accepts it.
    let event = Event::new(kind::SESSION_ACCOUNT_SWITCHED, Actor::User(ctx.user_id))
        .session(&session_id)
        .detail(serde_json::json!({
            "from_account_id": current_account_id,
            "to_account_id": target_id,
            "family": target_family,
            "takeover": takeover,
        }));
    let Some(recorded) =
        commit_switch(state.pool(), &session_id, current_account_id, target_id, bind_to, event)
            .await?
    else {
        return Err(AppError::not_found("no active token row to rebind"));
    };
    state.bus().publish_server(cctui_proto::ws::ServerEvent::Event { event: recorded });

    // The rebind reuses the SAME token string — clear any orphan-spam block on
    // its fingerprint so the fixed binding resolves immediately instead of
    // 401ing for the remainder of the (up to 300s) block window.
    state.clear_orphan_block_for_session(&session_id).await;

    // Dismiss the per-chat soft-limit banner.
    state.clear_soft_limit_block(&session_id).await;
    tracing::info!(
        session_id = %session_id,
        from = %current_account_id,
        to = %target_id,
        family = %target_family,
        "switched session account (soft-limit rebind)"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Repoint the session's live token row from `from` to `to` and insert its
/// audit `event` in one transaction.
///
/// `None` when no live row was still bound to `from`. The returned row is
/// committed but not yet published.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn commit_switch(
    pool: &sqlx::PgPool,
    session_id: &str,
    from: uuid::Uuid,
    to: uuid::Uuid,
    bind_to: uuid::Uuid,
    event: Event,
) -> Result<Option<cctui_server_kernel::events::EventRecord>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let updated = sqlx::query(
        "UPDATE session_tokens SET account_id = $3, user_id = $4 \
         WHERE session_id = $1 AND revoked_at IS NULL AND account_id = $2",
    )
    .bind(session_id)
    .bind(from)
    .bind(to)
    .bind(bind_to)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    let recorded = cctui_server_kernel::events::insert(pool, &mut *tx, event).await?;
    tx.commit().await?;
    Ok(Some(recorded))
}

/// Whose accounts a switch may target, in preference order, and whether a
/// target found through each takes the binding over to that user. The runner's
/// own accounts come first; an admin can also move the session onto theirs,
/// and anyone else who is not the runner (a machine owner over a grantee's run)
/// only onto theirs.
fn switch_account_pools(ctx: &AuthContext, runs_for: uuid::Uuid) -> Vec<(uuid::Uuid, bool)> {
    if ctx.user_id == runs_for {
        vec![(runs_for, false)]
    } else if ctx.is_admin() {
        vec![(runs_for, false), (ctx.user_id, true)]
    } else {
        vec![(ctx.user_id, true)]
    }
}

/// `account` as a credential id (naming its own family), an identity id or an
/// account name in `family`, among the accounts `user` owns or holds a live
/// share of.
async fn resolve_switch_target(
    pool: &sqlx::PgPool,
    account: &str,
    user: uuid::Uuid,
    family: cctui_server_kernel::accounts_types::Family,
) -> Result<Option<(uuid::Uuid, String)>, sqlx::Error> {
    let Ok(id) = uuid::Uuid::parse_str(account) else {
        return sqlx::query_as(
            "SELECT ap.id, ap.family \
             FROM account_providers ap JOIN accounts a ON a.id = ap.account_id \
             WHERE a.name = $1 AND ap.family = $3 AND (a.user_id = $2 OR EXISTS ( \
                 SELECT 1 FROM resource_shares rs \
                  WHERE rs.resource_type = 'account' AND rs.resource_id = a.id \
                    AND rs.grantee_id = $2 AND rs.revoked_at IS NULL)) \
             ORDER BY (a.user_id = $2) DESC, a.created_at \
             LIMIT 1",
        )
        .bind(account)
        .bind(user)
        .bind(family.label())
        .fetch_optional(pool)
        .await;
    };
    let direct: Option<(uuid::Uuid, String)> = sqlx::query_as(
        "SELECT ap.id, ap.family \
         FROM account_providers ap JOIN accounts a ON a.id = ap.account_id \
         WHERE ap.id = $1 AND (a.user_id = $2 OR EXISTS ( \
             SELECT 1 FROM resource_shares rs \
              WHERE rs.resource_type = 'account' AND rs.resource_id = a.id \
                AND rs.grantee_id = $2 AND rs.revoked_at IS NULL))",
    )
    .bind(id)
    .bind(user)
    .fetch_optional(pool)
    .await?;
    if direct.is_some() {
        return Ok(direct);
    }
    sqlx::query_as(
        "SELECT ap.id, ap.family \
         FROM account_providers ap JOIN accounts a ON a.id = ap.account_id \
         WHERE a.id = $1 AND ap.family = $3 AND (a.user_id = $2 OR EXISTS ( \
             SELECT 1 FROM resource_shares rs \
              WHERE rs.resource_type = 'account' AND rs.resource_id = a.id \
                AND rs.grantee_id = $2 AND rs.revoked_at IS NULL)) \
         LIMIT 1",
    )
    .bind(id)
    .bind(user)
    .bind(family.label())
    .fetch_optional(pool)
    .await
}

/// The credentials in `family` a switch of this binding accepts, in the order
/// [`switch_account_pools`] tries them.
async fn switch_options(
    pool: &sqlx::PgPool,
    family: &str,
    current: uuid::Uuid,
    pools: &[(uuid::Uuid, bool)],
) -> Result<Vec<SwitchOption>, sqlx::Error> {
    let mut out: Vec<SwitchOption> = Vec::new();
    for &(user, takeover) in pools {
        let rows: Vec<(uuid::Uuid, uuid::Uuid, String, String)> = sqlx::query_as(
            "SELECT ap.id, a.id, a.name, ap.provider \
             FROM account_providers ap JOIN accounts a ON a.id = ap.account_id \
             WHERE ap.family = $1 AND ap.id <> $3 AND (a.user_id = $2 OR EXISTS ( \
                 SELECT 1 FROM resource_shares rs \
                  WHERE rs.resource_type = 'account' AND rs.resource_id = a.id \
                    AND rs.grantee_id = $2 AND rs.revoked_at IS NULL)) \
             ORDER BY (a.user_id = $2) DESC, a.name",
        )
        .bind(family)
        .bind(user)
        .bind(current)
        .fetch_all(pool)
        .await?;
        for (credential_id, account_id, account_name, provider) in rows {
            if !out.iter().any(|o| o.credential_id == credential_id) {
                out.push(SwitchOption {
                    credential_id,
                    account_id,
                    account_name,
                    provider,
                    takeover,
                });
            }
        }
    }
    Ok(out)
}

/// `GET /api/v1/sessions/{id}/bindings` — the session's active per-family
/// credential bindings, one entry per family it carries, each with the
/// accounts the caller may switch it to.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn session_bindings<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> Result<Json<Vec<SessionBinding>>, AppError> {
    let rows: Vec<(String, uuid::Uuid, uuid::Uuid, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (ap.family) ap.family, ap.id, acc.id, acc.name \
         FROM session_tokens t \
         JOIN account_providers ap ON ap.id = t.account_id \
         JOIN accounts acc ON acc.id = ap.account_id \
         WHERE t.session_id = $1 AND t.revoked_at IS NULL \
         ORDER BY ap.family, t.created_at DESC",
    )
    .bind(&session_id)
    .fetch_all(state.pool())
    .await?;
    let pools = state
        .acting_user(&session_id, None)
        .await
        .map_or_else(Vec::new, |runs_for| switch_account_pools(&ctx, runs_for));
    let mut bindings = Vec::with_capacity(rows.len());
    for (family, credential_id, account_id, account_name) in rows {
        let options = switch_options(state.pool(), &family, credential_id, &pools).await?;
        bindings.push(SessionBinding { family, credential_id, account_id, account_name, options });
    }
    Ok(Json(bindings))
}

/// `POST /api/v1/sessions/{id}/resume` — explicitly revive an exited durable
/// conversation in place. The adapter reuses the original transcript identity;
/// this is not a fork.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn resume_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> Result<(StatusCode, Json<cctui_proto::api::SpawnResponse>), AppError> {
    crate::routes::spawn::authorize_session_launch(&state, &ctx, &session_id).await?;
    // Pass the working_dir so the daemon can resume even after archiving ran
    // `claude rm` (which deletes the on-disk job state.json but keeps the
    // conversation transcript) — the daemon falls back to local_id + this cwd.
    let working_dir: Option<String> =
        crate::store::sessions::working_dir(state.pool(), &session_id).await.ok().flatten();

    // Re-mint the gateway env for the session's bound OAuth account so the
    // revived worker keeps routing through the gateway instead of hitting the
    // default upstream with no credential and 401ing.
    let env = state.resume_env_for_session(&session_id).await;
    regrant_spawn_capability(&state, &session_id).await;

    let command_id = uuid::Uuid::new_v4();
    crate::ws::send_tracked(
        &state,
        &session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::Resume {
            local_id: session_id.clone(),
            working_dir,
            env,
            command_id: Some(command_id),
        },
    )
    .await
    .map_err(|e| {
        state.pending_commands().remove(&command_id);
        tracing::warn!(%session_id, error = %e, "resume dispatch failed");
        AppError::new(StatusCode::SERVICE_UNAVAILABLE, format!("resume failed: {e}"))
    })?;
    crate::store::sessions::set_inactive(state.pool(), &session_id, true).await?;
    state.fill_spawner(&session_id, ctx.user_id).await;
    tracing::info!(session_id = %session_id, "resume dispatched");
    events::record(
        &state,
        Event::new(kind::SESSION_RESUMED, Actor::User(ctx.user_id))
            .session(&session_id)
            .detail(serde_json::json!({ "origin": "manual" })),
    );
    Ok(crate::ws::dispatched(command_id))
}

/// Make sure a revived session holds a spawn capability before it relaunches, so
/// the `CctuiAgent` it is shown is one every replica lets it use.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub(crate) async fn regrant_spawn_capability<S: SessionsContext>(state: &S, session_id: &str) {
    if state.spawn_capability_for(session_id).await.is_none() {
        tracing::warn!(%session_id, "no spawn capability could be granted on revival");
    }
}

/// `POST /api/v1/sessions/{id}/set-model` — change the model and/or reasoning
/// effort of a running session in place.
///
/// Agent-asymmetric: the codex
/// adapter records the override and carries it on the next `turn/start` (a
/// stable per-turn override), then echoes the resolved model/effort
/// back as an `AdapterEvent::Status` (which updates the DB row + chip); the
/// claude-code adapter rejects it with a clear "fork to change model" error
/// (the webui pre-empts that by offering the fork affordance for claude
/// sessions).
///
/// Mints a `command_id` so the adapter echoes back an
/// `AdapterEvent::CommandResult` → `ServerEvent::CommandResult`; the webui
/// awaits it before confirming the change.
/// Returns the id in the response body, mirroring interrupt.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn set_model<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
    Json(req): Json<cctui_proto::api::SetModelRequest>,
) -> Result<(StatusCode, Json<cctui_proto::api::SpawnResponse>), AppError> {
    let norm = |s: Option<String>| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let model = norm(req.model);
    let effort = norm(req.effort);
    if model.is_none() && effort.is_none() {
        return Err(AppError::bad_request("model or effort must be set"));
    }
    let command_id = uuid::Uuid::new_v4();
    let _ = crate::ws::send_tracked(
        &state,
        &session_id,
        command_id,
        cctui_proto::adapter::AdapterCommand::SetModel {
            local_id: session_id.clone(),
            model: model.clone(),
            effort: effort.clone(),
            command_id: Some(command_id),
        },
    )
    .await;
    tracing::info!(session_id = %session_id, %command_id, ?model, ?effort, "set-model dispatched");
    events::record(
        &state,
        Event::new(kind::SESSION_MODEL_CHANGED, Actor::User(ctx.user_id))
            .session(&session_id)
            .detail(
                serde_json::json!({ "model": model, "effort": effort, "command_id": command_id }),
            ),
    );
    Ok(crate::ws::dispatched(command_id))
}

/// `adapter_id, machine_uuid, working_dir, user_id, permission_mode` of the
/// session a fork copies.
type ForkParentRow = (
    Option<String>,
    Option<uuid::Uuid>,
    String,
    Option<uuid::Uuid>,
    Option<String>,
    Option<String>,
);

fn fork_detail(
    parent: &str,
    child: Option<&str>,
    command_id: uuid::Uuid,
    adapter_id: &str,
) -> serde_json::Value {
    serde_json::json!({
        "parent_session_id": parent,
        "child_session_id": child,
        "command_id": command_id,
        "adapter_id": adapter_id,
    })
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn fork_service_tier<S: SessionsContext>(
    state: &S,
    session_id: &str,
    child_key: &str,
    adapter_id: &str,
) -> Option<String> {
    if cctui_server_kernel::accounts_types::Family::from_adapter(adapter_id)
        != Ok(cctui_server_kernel::accounts_types::Family::Openai)
    {
        return None;
    }
    let chosen = crate::session_overrides::inherit_speed(state.pool(), child_key, session_id).await;
    let account_settings = state.resolve_session_settings(session_id).await;
    Some(cctui_server_kernel::execution_settings::resolve_service_tier(
        chosen.as_deref(),
        account_settings.as_ref(),
    ))
}

fn fork_frame(
    adapter_id: &str,
    parent_local_id: &str,
    spec: cctui_proto::adapter::SessionSpec,
    command_id: uuid::Uuid,
    session_id: Option<String>,
    extract: Option<cctui_proto::adapter::ForkExtract>,
) -> cctui_proto::ws::DaemonFrameDown {
    cctui_proto::ws::DaemonFrameDown::Command {
        adapter_id: adapter_id.to_owned(),
        command: Box::new(cctui_proto::adapter::AdapterCommand::Fork {
            parent_local_id: parent_local_id.to_owned(),
            spec,
            command_id: Some(command_id),
            session_id,
            extract,
        }),
        trace: None,
    }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn inherit_fork_context<S: SessionsContext>(state: &S, child_key: &str, parent_id: &str) {
    crate::session_overrides::inherit(state.pool(), child_key, parent_id).await;
    crate::session_voice::inherit(state.pool(), child_key, parent_id).await;
    if state.config().features.contains(cctui_proto::features::Feature::Context) {
        crate::routes::context::inherit_intent(state.pool(), child_key, parent_id).await;
    } else {
        crate::routes::context::ownership::inherit(state.pool(), child_key, parent_id, None).await;
    }
}

/// `POST /api/v1/sessions/{id}/fork` — fork an existing conversation into a
/// brand-new session, optionally changing model/effort at fork time.
///
/// Resolves the parent's `(adapter_id, machine_uuid, working_dir)` from the DB,
/// builds a [`SessionSpec`] (`working_dir` inherited from the parent; model/effort
/// from the request, which the webui pre-fills with the parent's current
/// values), and dispatches an [`AdapterCommand::Fork`] to the owning daemon. The
/// child links back to the parent via `SessionMeta::parent_local_id` on its
/// `SessionStarted` (resolved into `parent_id` server-side) — the parent row is
/// left untouched, so reopening an archived session as a fork does not revive or
/// re-flip it. Returns a `command_id` the webui can await like a spawn.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn fork_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(session_id): Path<String>,
    Json(req): Json<cctui_proto::api::ForkRequest>,
) -> Result<(StatusCode, Json<cctui_proto::api::ForkResponse>), AppError> {
    let norm = |s: Option<String>| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());

    // Resolve the parent: adapter + machine + cwd. The fork inherits the
    // parent's working directory, adapter and permission mode; only model/effort/name/prompt can
    // be overridden by the caller.
    let row: Option<ForkParentRow> = sqlx::query_as(concat!(
        "SELECT s.adapter_id, s.machine_uuid, s.working_dir, s.user_id, s.permission_mode, ",
        cctui_server_kernel::chosen_mode_sql!("s"),
        " FROM sessions s WHERE s.id = $1",
    ))
    .bind(&session_id)
    .fetch_optional(state.pool())
    .await?;
    let Some((adapter_id, machine_uuid, working_dir, owner, reported, chosen)) = row else {
        return Err(AppError::not_found("session not found"));
    };
    let Some(adapter_id) = adapter_id else {
        return Err(AppError::conflict("session has no adapter (legacy) — cannot fork"));
    };
    let Some(machine_uuid) = machine_uuid else {
        return Err(AppError::conflict("session has no machine — cannot fork"));
    };
    let mode = PermissionMode::to_give(chosen.as_deref(), reported.as_deref());
    crate::routes::spawn::log_start("fork", kind.as_deref(), &ctx, mode);
    crate::routes::spawn::refuse_wider(kind.as_deref(), &ctx, mode)?;
    state.authorize_launch(&ctx, machine_uuid).await?;
    crate::routes::spawn::refuse_foreign_account(&state, &ctx, &session_id).await?;

    // Subset forks slice the parent's on-disk transcript — a claude
    // primitive only. Codex has no partial-fork mechanism, so reject it here
    // rather than let the daemon silently full-fork.
    if req.extract.is_some() && adapter_id != "claude-code" {
        return Err(AppError::conflict(
            "partial fork (from/after/selected messages) is only supported for claude sessions",
        ));
    }

    let command_id = uuid::Uuid::new_v4();
    // Pre-mint the child session id for claude (which accepts a caller-supplied
    // `--session-id`) so we can return it and the webui can open the new
    // conversation right away. Codex mints its own thread id, so we
    // don't claim one for it.
    let is_claude = adapter_id == "claude-code";
    let child_session_id = is_claude.then(|| uuid::Uuid::new_v4().to_string());
    let child_key = child_session_id.clone().unwrap_or_else(|| command_id.to_string());
    let mut spec = cctui_proto::adapter::SessionSpec {
        adapter_id: cctui_proto::adapter::AdapterId::new(&adapter_id),
        working_dir: Some(working_dir.clone()),
        prompt: norm(req.prompt),
        name: norm(req.name),
        permission_mode: mode,
        effort: norm(req.effort),
        model: norm(req.model),
        service_tier: fork_service_tier(&state, &session_id, &child_key, &adapter_id).await,
        env: if is_claude {
            state.fork_env_for_session(&session_id, &child_key).await?
        } else {
            std::collections::BTreeMap::new()
        },
        bootstrap: serde_json::Value::Null,
        parent_local_id: None,
        hook_policy: None,
    };
    state.inherit_for_launch(&session_id, &child_key, &mut spec).await?;
    let failed = crate::commands::FailedSpawnRow {
        session_id: child_key.clone(),
        machine_id: machine_uuid,
        user_id: owner.unwrap_or(ctx.user_id),
        adapter_id: adapter_id.clone(),
        working_dir,
        name: spec.name.clone(),
        model: spec.model.clone(),
        effort: spec.effort.clone(),
    };
    let parent = Some(session_id.clone());
    crate::commands::track_command(state.pending_commands(), command_id, parent, Some(failed));
    let frame = fork_frame(
        &adapter_id,
        &session_id,
        spec,
        command_id,
        child_session_id.clone(),
        req.extract,
    );
    inherit_fork_context(&state, &child_key, &session_id).await;
    if let Some(mode) = mode {
        chosen_mode::keep(state.pool(), &child_key, mode).await?;
    }
    state.remember_spawner(&child_key, ctx.user_id, None).await;
    if let Err(err) = state.bus().command_daemon_for_session(machine_uuid, &session_id, frame).await
    {
        state.pending_commands().remove(&command_id);
        let detail = state.delivery_detail(machine_uuid, &err);
        return Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE, detail.await));
    }
    tracing::info!(parent = %session_id, %command_id, %adapter_id, child = ?child_session_id, "fork dispatched");
    events::record(
        &state,
        Event::new(kind::SESSION_FORKED, Actor::User(ctx.user_id))
            .session(&session_id)
            .machine(machine_uuid)
            .detail(fork_detail(&session_id, child_session_id.as_deref(), command_id, &adapter_id)),
    );
    Ok((
        StatusCode::ACCEPTED,
        Json(cctui_proto::api::ForkResponse {
            command_id,
            status: "dispatched".into(),
            session_id: child_session_id,
        }),
    ))
}

/// The session's auto-approve toggle as shown to clients; off with the feature off.
async fn auto_approve_shown<S: SessionsContext>(state: &S, session_id: &str) -> bool {
    crate::routes::daemon::events::prompts::auto_approve_on(state, session_id).await
}

/// `POST /api/v1/sessions/{id}/auto-approve` — toggle cctui-side auto-approve.
///
/// When on, incoming permission requests for this session are
/// answered `allow` immediately, by every replica and across restarts.
///
/// On is a person's choice, as with the session's other settings.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set_auto_approve<S: SessionsContext>(
    State(state): State<S>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(session_id): Path<String>,
    Json(req): Json<cctui_proto::api::AutoApproveRequest>,
) -> Result<StatusCode, AppError> {
    if !state.config().features.contains(Feature::AutoApprove) {
        return Err(AppError::not_found("auto-approve is turned off"));
    }
    if req.enabled && !kind.is_some_and(|Extension(kind)| kind.is_human()) {
        return Err(AppError::forbidden("only a person may turn this on"));
    }
    if !crate::session_overrides::set_auto_approve(state.pool(), &session_id, req.enabled).await? {
        return Err(AppError::not_found("session not found"));
    }
    tracing::info!(session_id = %session_id, enabled = req.enabled, "auto-approve toggled");
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v1/sessions/{id}/auto-archive`: archive when the next turn ends.
///
/// Same guards as a spawn's `auto_archive`: never pinned, never while a child
/// is live. `enabled: false` cancels it.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set_auto_archive<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
    Json(req): Json<cctui_proto::api::AutoArchiveRequest>,
) -> Result<StatusCode, AppError> {
    if !crate::auto_archive::arm(state.pool(), &session_id, req.enabled).await? {
        return Err(AppError::not_found("no such session, or it is archived"));
    }
    tracing::info!(%session_id, enabled = req.enabled, "archive when done toggled");
    Ok(StatusCode::NO_CONTENT)
}

/// Archive a session: dismiss it from the default list.
///
/// Best-effort dispatches
/// `Remove` to the owning daemon — for claude-code that stops the worker and
/// then runs `claude rm` so the session also disappears from Claude Code's
/// native `claude agents` view; for codex it is a plain kill. Then
/// marks the row `archived` and drops it from the live registry. The
/// conversation transcript is preserved. Reversible (cctui-side) via
/// `unarchive_session`, though the underlying claude job is gone by then.
///
/// A pinned session is the human's "do not lose this" mark: it is refused
/// with `409 Conflict` unless the caller passes `?force=true`, which only the
/// webui's deliberate single-row gesture does. Scripts, macros and sweeps
/// never force, so a pin is never undone by an automation.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn archive_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(session_id): Path<String>,
    Query(q): Query<ArchiveQuery>,
) -> Result<StatusCode, AppError> {
    if q.force && kind.as_deref().is_some_and(|kind| kind.client().is_some()) {
        return Err(AppError::bad_request("a client key may not set \"force\""));
    }
    let actor = Actor::of(&ctx, kind.as_deref());
    let outcome = archive_one(&state, &session_id, q.force, RemoveInitiator::User, actor).await?;
    match outcome {
        ArchiveOutcome::Archived => Ok(StatusCode::NO_CONTENT),
        ArchiveOutcome::SkippedPinned => {
            Err(AppError::conflict("session is pinned; unpin it or pass ?force=true"))
        }
    }
}

/// Query string of `POST /sessions/{id}/archive`.
#[derive(Debug, Default, Deserialize)]
pub struct ArchiveQuery {
    /// Archive even when the session is pinned. Reserved for an explicit human
    /// gesture on that one session; never set by automations.
    #[serde(default)]
    pub force: bool,
}

/// Ask the owning daemon to remove `session_id`'s underlying job.
///
/// Tracked so a
/// refusal surfaces as a `ServerEvent::CommandResult` rather than reading as a
/// clean archive; one that cannot be delivered is repeated by
/// [`crate::owed_stops`] when a person archived the session.
///
/// `initiator` decides whether a claude job cctui did not start is removed at
/// all: only a human's archive may, an automatic sweep leaves it running.
pub async fn dispatch_remove<S: SessionsContext>(
    state: &S,
    session_id: &str,
    initiator: RemoveInitiator,
) {
    let command_id = uuid::Uuid::new_v4();
    let command = remove_command(session_id, command_id, initiator);
    match crate::ws::send_tracked(state, session_id, command_id, command).await {
        Ok(()) => {
            crate::owed_stops::withdraw(state.pool(), session_id).await;
        }
        Err(err) => {
            state.pending_commands().remove(&command_id);
            tracing::warn!(%session_id, %err, "archive could not reach the owning daemon");
        }
    }
}

/// The `Remove` a [`dispatch_remove`] puts on the wire.
#[must_use]
pub fn remove_command(
    session_id: &str,
    command_id: uuid::Uuid,
    initiator: RemoveInitiator,
) -> cctui_proto::adapter::AdapterCommand {
    cctui_proto::adapter::AdapterCommand::Remove {
        local_id: session_id.to_owned(),
        command_id: Some(command_id),
        initiator,
    }
}

/// Archive a single session (+ its subagents) — the reusable core shared by the
/// single-session route and the batch route.
///
/// Marks the row `archived` and clears classifier signals, then dispatches
/// `Remove` and drops it from the live registry. A human's archive holds that
/// teardown for [`crate::undo_window::UNDO_WINDOW`], so an unarchive inside it
/// finds the session still running.
///
/// Pinned sessions are protected: without `force` a pinned session (or a
/// pinned child of the session) is left untouched and the call reports
/// [`ArchiveOutcome::SkippedPinned`]. `force` is the human's explicit
/// single-session gesture; every automation passes `false`.
pub async fn archive_one<S: SessionsContext>(
    state: &S,
    session_id: &str,
    force: bool,
    initiator: RemoveInitiator,
    actor: Actor,
) -> Result<ArchiveOutcome, sqlx::Error> {
    let outcome = archive_single(state, session_id, force, false, initiator, actor.clone()).await?;
    if outcome == ArchiveOutcome::Archived {
        archive_ended_thread_root(state, session_id, initiator, actor).await;
    }
    Ok(outcome)
}

/// [`archive_one`] for a session another one takes over from: whoever asked for
/// that did not ask to stop a child that works at this moment.
pub async fn archive_replaced<S: SessionsContext>(
    state: &S,
    session_id: &str,
    initiator: RemoveInitiator,
    actor: Actor,
) -> Result<ArchiveOutcome, sqlx::Error> {
    let outcome = archive_single(state, session_id, false, true, initiator, actor.clone()).await?;
    if outcome == ArchiveOutcome::Archived {
        archive_ended_thread_root(state, session_id, initiator, actor).await;
    }
    Ok(outcome)
}

/// Once every follow-up of a thread is archived, its ended, unpinned root is
/// archived too, or it would stay listed in Completed on its own.
async fn archive_ended_thread_root<S: SessionsContext>(
    state: &S,
    session_id: &str,
    initiator: RemoveInitiator,
    actor: Actor,
) {
    let thread = match crate::followup::thread_of(state.pool(), session_id).await {
        Ok(thread) => thread,
        Err(err) => {
            tracing::warn!(%session_id, %err, "thread lookup for the root archive failed");
            return;
        }
    };
    let Some(root) = thread.first().filter(|root| thread.len() > 1 && root.id != session_id) else {
        return;
    };
    let ids: Vec<&str> = thread.iter().map(|t| t.id.as_str()).collect();
    let ready: Result<Option<bool>, sqlx::Error> = sqlx::query_scalar(
        "SELECT bool_and(CASE WHEN id = $2 \
                    THEN status <> 'archived' AND NOT pinned \
                         AND (status IN ('ended', 'failed') OR ended_at IS NOT NULL) \
                    ELSE status = 'archived' END) \
           FROM sessions WHERE id = ANY($1)",
    )
    .bind(&ids)
    .bind(&root.id)
    .fetch_one(state.pool())
    .await;
    match ready {
        Ok(Some(true)) => {}
        Ok(_) => return,
        Err(err) => {
            tracing::warn!(%session_id, %err, "thread state for the root archive failed");
            return;
        }
    }
    if let Err(err) = archive_single(state, &root.id, false, false, initiator, actor).await {
        tracing::warn!(%session_id, root = %root.id, %err, "thread root archive failed");
    }
}

async fn archive_single<S: SessionsContext>(
    state: &S,
    session_id: &str,
    force: bool,
    spare_live: bool,
    initiator: RemoveInitiator,
    actor: Actor,
) -> Result<ArchiveOutcome, sqlx::Error> {
    if !force {
        let pinned: Option<bool> = sqlx::query_scalar("SELECT pinned FROM sessions WHERE id = $1")
            .bind(session_id)
            .fetch_optional(state.pool())
            .await?;
        if pinned == Some(true) {
            tracing::info!(session_id = %session_id, "archive skipped: session is pinned");
            return Ok(ArchiveOutcome::SkippedPinned);
        }
    }
    // Archive the session AND every descendant nested under it, at any depth.
    // Archiving a *child* does not touch the parent (no `parent_id` cascade
    // upward), a pinned descendant is never swept along unless forced, and only
    // someone else's explicit archive stops a live descendant: a sweep, a
    // follow-up and a session's own timer leave it running and listed.
    let children =
        crate::store::sessions::descendants(state.pool(), session_id).await.unwrap_or_default();
    let swept = spare_live
        || match &actor {
            Actor::Reaper | Actor::System => true,
            Actor::Agent(by) => by == session_id,
            _ => false,
        };
    let kept = if swept {
        crate::auto_archive::kept_alive_under(state.pool(), &children).await
    } else {
        HashSet::new()
    };
    let descendant_ids: Vec<String> =
        children.iter().map(|c| c.id.clone()).filter(|id| !kept.contains(id)).collect();
    // Clear the classifier signals on archive so a session that was waiting on
    // input doesn't keep its ✋ "needs input" glyph in the archived view — an
    // archived session is, by definition, no longer waiting on anyone.
    let mut tx = state.pool().begin().await?;
    let archived: Vec<String> = sqlx::query_scalar(
        "UPDATE sessions SET status = 'archived', tempo = NULL, agent_state = NULL, \
                activity = NULL, soft_limit_reason = NULL, archived_by = $4 \
         WHERE (id = $1 OR id = ANY($3)) AND (pinned = false OR $2) \
         RETURNING id",
    )
    .bind(session_id)
    .bind(force)
    .bind(&descendant_ids)
    .bind(initiator.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let parent_archived = archived.iter().any(|id| id == session_id);
    if parent_archived {
        // Before the commit: the undo window of every row it archives is read
        // from this event, so it must be visible no later than the rows.
        let descendants: Vec<&String> = archived.iter().filter(|id| *id != session_id).collect();
        let mut detail = archived_detail(descendants.len(), initiator, swept.then_some(kept.len()));
        detail["descendants"] = serde_json::json!(descendants);
        let event = Event::new(kind::SESSION_ARCHIVED, actor.clone()).session(session_id);
        if let Err(err) = events::record_now(state, event.detail(detail)).await {
            tracing::warn!(%session_id, %err, "session.archived event insert failed");
        }
    }
    tx.commit().await?;
    state.session_archived(&archived).await;
    let teardown = ArchiveTeardown {
        session_id: session_id.to_owned(),
        job_children: crate::store::sessions::job_children(&children, &archived)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
        children: children.into_iter().map(|c| c.id).filter(|c| archived.contains(c)).collect(),
        archived,
        initiator,
        ends_wakes: !swept,
    };
    let children = teardown.children.clone();
    // A sweep archives a session for its silence, which a machine that is away
    // explains just as well, so only a person's archive is made up for later.
    if initiator == RemoveInitiator::User {
        let mut stops = teardown.job_children.clone();
        stops.push(session_id.to_owned());
        crate::owed_stops::note(state.pool(), &stops).await;
    }
    if parent_archived && actor.is_user() {
        let state = state.clone();
        crate::undo_window::PendingTeardowns::global().schedule(
            session_id,
            crate::undo_window::UNDO_WINDOW,
            async move {
                if still_archived(&state, &teardown.session_id).await {
                    teardown.run(&state).await;
                }
            },
        );
    } else {
        teardown.run(state).await;
    }
    tracing::info!(session_id = %session_id, children = children.len(), "session archived");
    Ok(ArchiveOutcome::Archived)
}

/// What an archive tears down once its undo window has passed.
struct ArchiveTeardown {
    session_id: String,
    archived: Vec<String>,
    job_children: Vec<String>,
    children: Vec<String>,
    initiator: RemoveInitiator,
    /// Somebody else ended the sessions. One that archived itself, was swept for its
    /// silence or is replaced goes on when its wake is due.
    ends_wakes: bool,
}

impl ArchiveTeardown {
    #[tracing::instrument(target = "otel", skip_all)]
    async fn run<S: SessionsContext>(&self, state: &S) {
        if self.ends_wakes
            && let Err(err) = crate::inbox::timer::end_wakes(state.pool(), &self.archived).await
        {
            tracing::warn!(session_id = %self.session_id, %err, "wakes of an archived session stay");
        }
        // An archived session is over: its gateway credential dies with it, as
        // on a reported end, or its live token keeps counting as load on its
        // account in `in_flight_by_provider`. The revoked row still names the
        // account, so an unarchive + resume re-mints a fresh one.
        for id in &self.archived {
            state.revoke_session_tokens(id).await;
        }
        // Deepest first, and always before the parent: a live descendant holds
        // its parent's worktree, and `claude rm` refuses a job whose worktree is
        // the working directory of a live session. Task-tool subagents are
        // covered by their parent's `Remove`; CctuiAgent children and forks own
        // a claude job each.
        for child in &self.job_children {
            dispatch_remove(state, child, self.initiator).await;
        }
        dispatch_remove(state, &self.session_id, self.initiator).await;
        forget_live_state(state, &self.session_id).await;
        for child in &self.children {
            forget_live_state(state, child).await;
        }
    }
}

/// Drops what the server keeps in memory of a session that is over.
pub async fn forget_live_state<S: SessionsContext>(state: &S, session_id: &str) {
    state.registry().write().await.deregister(session_id);
    crate::guard_step::forget(session_id);
    state.bus().deregister_session_stream(session_id);
}

/// A DB error counts as archived, so the teardown runs as it would have.
async fn still_archived<S: SessionsContext>(state: &S, session_id: &str) -> bool {
    sqlx::query_scalar::<_, String>("SELECT status FROM sessions WHERE id = $1")
        .bind(session_id)
        .fetch_optional(state.pool())
        .await
        .map_or(true, |status| status.as_deref() == Some("archived"))
}

/// `session.archived` detail. A sweep also records how many live descendants
/// it left running.
#[must_use]
pub fn archived_detail(
    children: usize,
    initiator: RemoveInitiator,
    children_live: Option<usize>,
) -> serde_json::Value {
    let mut detail = serde_json::json!({ "children": children, "initiator": initiator.as_str() });
    if let Some(live) = children_live {
        detail["children_live"] = serde_json::json!(live);
    }
    detail
}

/// Un-archive a session: clear the sticky `archived` state back to
/// `inactive` so it reappears in the default list and can re-derive its
/// status from activity.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn unarchive_session<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    unarchive_one(&state, &session_id, ctx.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Whether `session_id`'s last archive is still inside its undo window, on
/// any replica: its teardown may not have run yet.
async fn archived_within_undo_window<S: SessionsContext>(
    state: &S,
    session_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM events \
                         WHERE kind = $1 AND session_id = $2 \
                           AND occurred_at > now() - make_interval(secs => $3))",
    )
    .bind(kind::SESSION_ARCHIVED)
    .bind(session_id)
    .bind(crate::undo_window::UNDO_WINDOW.as_secs_f64())
    .fetch_one(state.pool())
    .await
}

async fn unarchive_one<S: SessionsContext>(
    state: &S,
    session_id: &str,
    by: uuid::Uuid,
) -> Result<(), sqlx::Error> {
    let undone = crate::undo_window::PendingTeardowns::global().cancel(session_id);
    let descendants = crate::undo_window::archived_with(state, session_id).await?;
    let torn_down = !undone && !archived_within_undo_window(state, session_id).await?;
    for child in &descendants {
        crate::owed_stops::withdraw(state.pool(), child).await;
        crate::store::sessions::set_inactive(state.pool(), child, true).await?;
    }
    crate::owed_stops::withdraw(state.pool(), session_id).await;
    if crate::store::sessions::set_inactive(state.pool(), session_id, true).await? {
        if torn_down && state.registry().read().await.get(session_id).is_none() {
            sqlx::query("UPDATE sessions SET agent_state = 'stopped' WHERE id = $1")
                .bind(session_id)
                .execute(state.pool())
                .await?;
        }
        regrant_spawn_capability(state, session_id).await;
        tracing::info!(
            session_id = %session_id,
            undone,
            descendants = descendants.len(),
            "session unarchived"
        );
        events::record(
            state,
            Event::new(kind::SESSION_UNARCHIVED, Actor::User(by)).session(session_id),
        );
    }
    Ok(())
}

/// Pin (star) a session: it sorts above everything in the live list
/// and is exempt from the auto-archive reaper regardless of heartbeat age.
///
/// An archived session stays archived; reviving it is an explicit unarchive.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn pin_session<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    pin_one(&state, &session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pin_one<S: SessionsContext>(state: &S, session_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE sessions SET pinned = true, pinned_at = now() WHERE id = $1")
        .bind(session_id)
        .execute(state.pool())
        .await?;
    tracing::info!(session_id = %session_id, "session pinned");
    Ok(())
}

/// Unpin a session — returns it to normal recency sorting and makes it eligible
/// for auto-archive again.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn unpin_session<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
) -> Result<StatusCode, AppError> {
    unpin_one(&state, &session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unpin_one<S: SessionsContext>(state: &S, session_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE sessions SET pinned = false, pinned_at = NULL WHERE id = $1")
        .bind(session_id)
        .execute(state.pool())
        .await?;
    tracing::info!(session_id = %session_id, "session unpinned");
    Ok(())
}

/// `POST /api/v1/sessions/{id}/keepalive` — set or clear the prompt-cache
/// keep-alive schedule; answers with the stored schedule (`null` when off).
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn set_keepalive<S: SessionsContext>(
    State(state): State<S>,
    Path(session_id): Path<String>,
    Json(req): Json<cctui_proto::api::SessionKeepaliveRequest>,
) -> Result<Json<Option<cctui_proto::api::KeepaliveState>>, AppError> {
    match crate::keepalive::apply(&state, &session_id, &req).await {
        Ok(Some(Ok(schedule))) => Ok(Json(schedule)),
        Ok(Some(Err(msg))) => Err(AppError::bad_request(msg)),
        Ok(None) => Err(AppError::not_found("session not found")),
        Err(e) => Err(AppError::from(e)),
    }
}

/// `POST /api/v1/sessions/pin` — pin many sessions in one request. Mirrors the
/// batch archive route; per-id failures are logged but don't abort the batch.
// Linear batch loop with per-id error handling; complexity is per-id, not nesting.
#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn pin_sessions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<BatchIds>,
) -> StatusCode {
    let ids = match filter_owned_ids(&state, &ctx, &req.ids).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!("db error (batch pin authz): {e}");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };
    let mut ok = 0usize;
    for id in &ids {
        match pin_one(&state, id).await {
            Ok(()) => ok += 1,
            Err(e) => tracing::error!(session_id = %id, "batch pin db error: {e}"),
        }
    }
    tracing::info!(pinned = ok, requested = req.ids.len(), "batch pin");
    StatusCode::NO_CONTENT
}

/// `POST /api/v1/sessions/unpin` — the batch mirror of `unpin_session`.
// Linear batch loop with per-id error handling; complexity is per-id, not nesting.
#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn unpin_sessions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<BatchIds>,
) -> StatusCode {
    let ids = match filter_owned_ids(&state, &ctx, &req.ids).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!("db error (batch unpin authz): {e}");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };
    let mut ok = 0usize;
    for id in &ids {
        match unpin_one(&state, id).await {
            Ok(()) => ok += 1,
            Err(e) => tracing::error!(session_id = %id, "batch unpin db error: {e}"),
        }
    }
    tracing::info!(unpinned = ok, requested = req.ids.len(), "batch unpin");
    StatusCode::NO_CONTENT
}

/// Body for the batch archive/unarchive routes.
#[derive(Deserialize)]
pub struct BatchIds {
    pub ids: Vec<String>,
}

/// `POST /api/v1/sessions/archive` — archive many sessions in one request
/// (multi-select).
///
/// Each id is processed via [`archive_one`]; a per-id
/// failure is logged but does not abort the rest of the batch. Idempotent:
/// re-archiving an already-archived id is a no-op. Answers with the ids it
/// refused because they are pinned.
// Linear batch loop with per-id error handling; complexity is per-id, not nesting.
#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn archive_sessions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<BatchIds>,
) -> Result<Json<BatchArchiveResponse>, StatusCode> {
    let ids = match filter_owned_ids(&state, &ctx, &req.ids).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!("db error (batch archive authz): {e}");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    // A batch never touches a pinned session: a star means "do not lose this",
    // and a multi-select or a section sweep is exactly where one slips in.
    let mut out = BatchArchiveResponse::default();
    for id in &ids {
        match archive_one(&state, id, false, RemoveInitiator::User, Actor::User(ctx.user_id)).await
        {
            Ok(ArchiveOutcome::Archived) => out.archived += 1,
            Ok(ArchiveOutcome::SkippedPinned) => out.skipped_pinned.push(id.clone()),
            Err(e) => tracing::error!(session_id = %id, "batch archive db error: {e}"),
        }
    }
    tracing::info!(
        archived = out.archived,
        skipped_pinned = out.skipped_pinned.len(),
        requested = req.ids.len(),
        "batch archive"
    );
    Ok(Json(out))
}

/// `POST /api/v1/sessions/unarchive` — the batch mirror of `unarchive_session`.
// Linear batch loop with per-id error handling; complexity is per-id, not nesting.
#[allow(clippy::cognitive_complexity)]
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn unarchive_sessions<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<BatchIds>,
) -> StatusCode {
    let ids = match filter_owned_ids(&state, &ctx, &req.ids).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::error!("db error (batch unarchive authz): {e}");
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
    };
    let mut ok = 0usize;
    for id in &ids {
        match unarchive_one(&state, id, ctx.user_id).await {
            Ok(()) => ok += 1,
            Err(e) => tracing::error!(session_id = %id, "batch unarchive db error: {e}"),
        }
    }
    tracing::info!(unarchived = ok, requested = req.ids.len(), "batch unarchive");
    StatusCode::NO_CONTENT
}

/// [`normalize_last_message`] over the prose of a SQL-truncated prefix, past
/// the wrappers cctui put ahead of it: `cut` says the stored text ran past it,
/// so the preview is elided even when collapsing whitespace left it under the
/// limit.
///
/// Empty when the cut fell inside the wrappers: the prose is unknown.
#[allow(clippy::too_long_first_doc_paragraph)]
#[must_use]
pub fn preview_last_message(prefix: &str, cut: bool) -> String {
    let (blocks, prose) = cctui_proto::injected::split_injected(prefix);
    if cut && ((!blocks.is_empty() && prose.is_empty()) || opens_on_wrapper(prose)) {
        return String::new();
    }
    let shown = if prose.is_empty() { prefix } else { prose };
    let preview = named_agent_message(shown)
        .map_or_else(|| normalize_last_message(shown), |named| normalize_last_message(&named));
    if cut && !preview.ends_with('…') { format!("{preview}…") } else { preview }
}

/// `sender: words` of a message from another session or a room, out of its envelope.
fn named_agent_message(text: &str) -> Option<String> {
    use cctui_proto::injected::{PEER_TAGS, ROOM, attr_value};
    let rest = text.trim_start().strip_prefix('<')?;
    let tag = PEER_TAGS
        .into_iter()
        .chain([ROOM])
        .find(|tag| rest.strip_prefix(tag).is_some_and(|r| r.starts_with(char::is_whitespace)))?;
    let (attrs, inner) = rest[tag.len()..].split_once('>')?;
    let sender = attr_value(attrs, "from-name").or_else(|| attr_value(attrs, "from"))?;
    let name = sender.split(" (").next().unwrap_or_default();
    let words = inner.split(&format!("</{tag}>")).next().unwrap_or_default();
    Some(format!("{name}: {}", words.trim()))
}

/// Whether `text` opens on a wrapper tag cctui injects, closed or not.
fn opens_on_wrapper(text: &str) -> bool {
    text.trim_start().strip_prefix('<').is_some_and(|rest| {
        let name_len =
            rest.find(|c: char| !(c.is_ascii_lowercase() || c == '-')).unwrap_or(rest.len());
        cctui_proto::injected::InjectedKind::from_tag(&rest[..name_len]).is_some()
            && rest[name_len..].starts_with(|c: char| c == '>' || c.is_whitespace())
    })
}

/// normalize a session's last-message text for the sessions
/// table.
///
/// Collapses every run of ASCII/Unicode whitespace (newlines,
/// tabs, NBSP) into a single space so multi-line snippets don't blow
/// up row height when CSS doesn't fully suppress wrapping, and caps at
/// 200 chars + ellipsis as a backstop. CSS handles the *visual* truncation
/// to the column's actual rendered width (`text-overflow: ellipsis`).
#[must_use]
pub fn normalize_last_message(s: &str) -> String {
    const MAX_CHARS: usize = 200;
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut iter = collapsed.chars();
    let head: String = iter.by_ref().take(MAX_CHARS).collect();
    if iter.next().is_some() { format!("{head}…") } else { head }
}

/// `PUT /api/v1/sessions/{id}/draft`.
///
/// Replace a draft's stored spawn payload
/// in place, so an edit or autosave never has to discard and recreate the
/// row. Only `draft` rows are touched. A name in `env_keys` sent without a
/// value keeps its sealed value; a sealed name in neither is dropped.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id, session_id = %session_id))]
pub async fn update_draft<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    kind: Option<Extension<crate::auth::KeyKind>>,
    Path(session_id): Path<String>,
    Json(req): Json<SpawnRequest>,
) -> Result<Json<SpawnResponse>, AppError> {
    crate::routes::spawn::refuse_wider(kind.as_deref(), &ctx, req.permission_mode)?;
    let draft_id = uuid::Uuid::parse_str(&session_id)
        .map_err(|_| AppError::bad_request("session id must be a uuid"))?;
    let (machine_uuid, _) = state.resolve_owned_machine(&ctx, &req.machine_id).await?;
    let mut fields = DraftRowFields::from_request(&req);
    type Limits = sqlx::types::Json<cctui_proto::api::SpawnCapability>;
    let stored: Option<(Option<String>, Option<Limits>)> = sqlx::query_as(
        "SELECT metadata->>'draft_sealed_env', \
                NULLIF(metadata->'draft'->'spawn_capability', 'null'::jsonb) \
           FROM sessions WHERE id = $1 AND status = 'draft'",
    )
    .bind(&session_id)
    .fetch_optional(state.pool())
    .await?;
    let (stored_env, limits) = stored.ok_or_else(|| AppError::not_found("draft not found"))?;
    // The page does not know these, and saves whenever a draft is open.
    if let Some(limits) = limits.filter(|limits| limits.by_agent) {
        fields.payload.spawn_capability = Some(limits.0);
    }
    fields.payload.env = crate::routes::spawn::edited_draft_env(
        stored_env.as_deref(),
        &req.env_keys,
        &req.env,
        crate::crypto::vault_key,
    )?;
    let mut metadata =
        crate::routes::spawn::draft_metadata(fields.payload, crate::crypto::vault_key)?;
    metadata["draft_saved_at"] = serde_json::Value::String(Utc::now().to_rfc3339());
    let shown_prompt = metadata["draft"]["prompt"].as_str().map(str::to_owned);
    crate::scheduled_spawns::saved_by(state.pool(), &session_id, ctx.user_id).await?;
    let res = sqlx::query(
        r"UPDATE sessions
          SET machine_id = $2, machine_uuid = $3, working_dir = $4,
              metadata = CASE
                  WHEN metadata->'draft'->>'prompt' IS NOT DISTINCT FROM $10
                   AND metadata->'draft_sealed_prompt' IS NOT NULL
                  THEN jsonb_build_object('draft_sealed_prompt', metadata->'draft_sealed_prompt')
                  ELSE '{}'::jsonb
              END || $5,
              adapter_id = $6, session_name = $7, model = $8, effort = $9,
              last_heartbeat = now()
          WHERE id = $1 AND status = 'draft'",
    )
    .bind(&session_id)
    .bind(&req.machine_id)
    .bind(machine_uuid)
    .bind(&req.working_dir)
    .bind(&metadata)
    .bind(&fields.adapter_id)
    .bind(fields.name)
    .bind(fields.model)
    .bind(fields.effort)
    .bind(shown_prompt)
    .execute(state.pool())
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::not_found("draft not found"));
    }
    crate::spawn_labels::sync_draft(state.pool(), &session_id, &req.label_ids, ctx.owner_filter())
        .await;
    tracing::info!(draft = %session_id, "draft updated");
    Ok(Json(SpawnResponse {
        command_id: draft_id,
        status: SessionRowStatus::Draft.as_str().into(),
        account: None,
        session_id: None,
    }))
}

/// The row columns mirrored from a draft payload. Blank strings become NULL
/// so the list renders the row exactly like a freshly saved draft.
struct DraftRowFields<'a> {
    payload: SpawnRequest,
    adapter_id: String,
    name: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
}

impl<'a> DraftRowFields<'a> {
    fn from_request(req: &'a SpawnRequest) -> Self {
        let mut payload = req.clone();
        payload.env.clear();
        payload.save_draft = false;
        let non_blank = |v: &'a Option<String>| v.as_deref().filter(|s| !s.trim().is_empty());
        Self {
            payload,
            adapter_id: req.adapter_id.clone().unwrap_or_else(|| "claude-code".to_owned()),
            name: non_blank(&req.name),
            model: non_blank(&req.model),
            effort: non_blank(&req.effort),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Bucket, END_ROW_SQL, EndRow, RemoveInitiator, ResultRow, SessionChild, SqlParam,
        archived_detail, attention_from_bucket, bucket_from_signals, cap_unread, compile_node,
        derive_liveness, field_values_sql, make_snippet, normalize_last_message, remove_command,
        snippet_sql,
    };

    use cctui_proto::models::{Attention, Liveness};
    use chrono::{DateTime, Duration, Utc};

    fn bare_session(id: &str) -> cctui_proto::api::SessionListItem {
        serde_json::from_value(serde_json::json!({
            "id": id, "parent_id": null, "machine_id": "m", "working_dir": "/w",
            "status": "active", "metadata": {},
            "token_usage": serde_json::to_value(
                cctui_proto::models::TokenUsage::default()
            ).unwrap(),
        }))
        .unwrap()
    }

    /// The row says what the guard stops, as long as the session is in that step.
    #[test]
    fn a_live_row_says_what_the_guard_stops() {
        let session = serde_json::from_value(serde_json::json!({
            "id": "guard-row", "parent_id": null, "account_id": null, "machine_id": "m",
            "working_dir": "/w", "status": "active", "metadata": {},
            "registered_at": Utc::now(), "last_heartbeat": Utc::now(),
        }))
        .unwrap();
        let mut registry = crate::registry::Registry::new();
        registry.register(session);
        let row = || super::live_list_item(registry.get("guard-row").unwrap()).guard_stuck;
        let again =
            cctui_proto::guard_step::GuardAgain { step: 1, call: "git push".into(), times: 3 };
        let state = |step: i64| cctui_proto::guard_step::GuardStepState {
            step,
            calls: Some(cctui_proto::guard_step::GuardCalls {
                again: Some(again.clone()),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(row(), None);
        crate::guard_step::record("guard-row".into(), state(1));
        assert_eq!(row(), Some(again.clone()));
        crate::guard_step::record("guard-row".into(), state(2));
        assert_eq!(row(), None);
        crate::guard_step::forget_local("guard-row");
    }

    async fn seeded_session(test_name: &str) -> Option<(sqlx::PgPool, String)> {
        let url = cctui_server_kernel::test_support::db_url(test_name)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = uuid::Uuid::new_v4();
        let machine = uuid::Uuid::new_v4();
        let sid = format!("cct1086-{}", uuid::Uuid::new_v4());
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("u-{uid}"))
            .bind(format!("k-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mk-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status) \
             VALUES ($1, $2, $2, $3, '/w', 'active')",
        )
        .bind(&sid)
        .bind(machine)
        .bind(uid)
        .execute(&pool)
        .await
        .unwrap();
        // Renderable assistant lines interleaved with turn bookkeeping the
        // client never sees; the newest row is bookkeeping, as after any
        // completed turn.
        let payloads = [
            serde_json::json!({"role": "assistant", "text": "one"}),
            serde_json::json!({"role": "no_such_role", "text": "hidden a"}),
            serde_json::json!({"role": "assistant", "text": "two"}),
            serde_json::json!({"role": "assistant", "text": "three"}),
            serde_json::json!({"role": "no_such_role", "text": "hidden b"}),
            serde_json::json!({"role": "assistant", "text": "four"}),
            serde_json::json!({"role": "no_such_role", "text": "hidden c"}),
        ];
        for p in payloads {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2)",
            )
            .bind(&sid)
            .bind(p)
            .execute(&pool)
            .await
            .unwrap();
        }
        Some((pool, sid))
    }

    fn renderable(v: serde_json::Value) -> super::RenderableRow {
        (0, v, Utc::now(), None)
    }

    /// The final message is read off newest-first rows: its visible text
    /// rows join in seq order, its thinking rows are skipped, and the first
    /// row of anything else (a tool call, an older message, a user line)
    /// ends it.
    #[test]
    fn final_assistant_text_joins_the_last_message_and_skips_thinking() {
        let newest_first = [
            renderable(serde_json::json!({
                "type": "text", "content": "Session ended: completed", "meta": true,
                "kind": "system_marker",
            })),
            renderable(serde_json::json!({"type": "text", "content": "tail", "message_id": "m2"})),
            renderable(serde_json::json!({
                "type": "text", "content": "mulling", "kind": "thinking", "message_id": "m2",
            })),
            renderable(serde_json::json!({"type": "text", "content": "head", "message_id": "m2"})),
            renderable(serde_json::json!({"type": "tool_call", "tool": "Bash", "input": {}})),
            renderable(serde_json::json!({"type": "text", "content": "draft", "message_id": "m1"})),
            renderable(serde_json::json!({"type": "text", "content": "▷ User: go", "meta": false})),
        ];
        assert_eq!(
            super::final_assistant_text(&newest_first),
            (Some("m2".to_owned()), Some("head\n\ntail".to_owned()))
        );

        let codex = [
            renderable(serde_json::json!({"type": "text", "content": "why", "role": "Reasoning"})),
            renderable(serde_json::json!({"type": "text", "content": "done", "role": "Assistant"})),
            renderable(serde_json::json!({"type": "tool_call", "tool": "shell", "input": {}})),
            renderable(
                serde_json::json!({"type": "text", "content": "first", "role": "Assistant"}),
            ),
        ];
        assert_eq!(super::final_assistant_text(&codex), (None, Some("done".to_owned())));

        let only_user = [renderable(serde_json::json!({"type": "text", "content": "▷ User: hi"}))];
        assert_eq!(super::final_assistant_text(&only_user), (None, None));
        assert_eq!(super::final_assistant_text(&[]), (None, None));
    }

    fn result_row(adapter: &str, tempo: Option<&str>, agent_state: Option<&str>) -> ResultRow {
        ResultRow {
            adapter_id: Some(adapter.to_owned()),
            end_reason: None,
            ended_at: None,
            status: "active".to_owned(),
            tempo: tempo.map(str::to_owned),
            agent_state: agent_state.map(str::to_owned),
            activity: None,
            soft_limit_reason: None,
            turn_outcome: false,
            turn_ended_outcome: false,
        }
    }

    #[test]
    fn codex_is_done_once_its_thread_goes_idle_despite_the_stale_active_tempo() {
        assert!(!result_row("codex", Some("active"), Some("working")).done());
        assert!(!result_row("codex", Some("blocked"), Some("working")).done());
        assert!(result_row("codex", Some("active"), Some("idle")).done());
        assert!(result_row("codex", Some("hibernated"), Some("idle")).done());
        assert!(result_row("codex", Some("active"), Some("done")).done());
        assert!(!result_row("codex", None, None).done());
    }

    #[test]
    fn opencode_is_done_once_its_session_goes_idle() {
        assert!(!result_row("opencode", Some("working"), Some("working")).done());
        assert!(!result_row("opencode", Some("error"), Some("error")).done());
        assert!(result_row("opencode", Some("idle"), Some("idle")).done());
        assert!(!result_row("opencode", None, None).done());
    }

    #[test]
    fn an_idle_codex_or_opencode_session_locked_out_by_a_soft_limit_is_not_done() {
        for adapter in ["codex", "opencode"] {
            let mut row = result_row(adapter, Some("idle"), Some("idle"));
            row.soft_limit_reason = Some("switch account".to_owned());
            assert!(!row.done(), "{adapter}");
        }
    }

    #[test]
    fn claude_code_still_reads_the_classifier_bucket() {
        assert!(result_row("claude-code", Some("idle"), Some("done")).done());
        assert!(!result_row("claude-code", Some("idle"), Some("idle")).done());
        assert!(!result_row("claude-code", Some("active"), Some("done")).done());
        let mut ended = result_row("codex", Some("active"), Some("working"));
        ended.ended_at = Some(Utc::now());
        assert!(ended.done());
    }

    #[test]
    fn an_outcome_for_the_newest_turn_is_done_unless_the_session_is_busy() {
        for adapter in ["claude-code", "codex", "opencode"] {
            let mut hookless = result_row(adapter, None, None);
            assert!(!hookless.done(), "{adapter}");
            hookless.turn_outcome = true;
            assert!(hookless.done(), "{adapter}");
        }
        for (tempo, state) in [
            (Some("active"), None),
            (Some("blocked"), None),
            (None, Some("working")),
            (None, Some("running")),
        ] {
            let mut busy = result_row("claude-code", tempo, state);
            busy.turn_outcome = true;
            assert!(!busy.done(), "{tempo:?} {state:?}");
        }
        let mut locked = result_row("claude-code", None, None);
        locked.turn_outcome = true;
        locked.soft_limit_reason = Some("switch account".to_owned());
        assert!(!locked.done());
    }

    #[test]
    fn blocked_after_a_turn_end_outcome_is_done_but_not_during_a_live_prompt() {
        let mut answered = result_row("claude-code", Some("blocked"), Some("blocked"));
        answered.turn_outcome = true;
        answered.turn_ended_outcome = true;
        assert!(answered.done());

        let mut waiting = result_row("claude-code", Some("blocked"), Some("blocked"));
        assert!(!waiting.done(), "no outcome for the newest turn");
        waiting.turn_outcome = true;
        assert!(!waiting.done(), "an outcome declared mid-turn does not end it");

        for (tempo, state) in [(Some("active"), None), (Some("blocked"), Some("working"))] {
            let mut busy = result_row("claude-code", tempo, state);
            busy.turn_outcome = true;
            busy.turn_ended_outcome = true;
            assert!(!busy.done(), "{tempo:?} {state:?}");
        }
        let mut locked = answered;
        locked.soft_limit_reason = Some("switch account".to_owned());
        assert!(!locked.done());
    }

    fn contents(rows: &[super::RenderableRow]) -> Vec<String> {
        rows.iter().map(|(_, v, _, _)| v["content"].as_str().unwrap().to_owned()).collect()
    }

    async fn account_on(pool: &sqlx::PgPool, uid: uuid::Uuid, name: &str) -> uuid::Uuid {
        let account = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO accounts (id, user_id, name) VALUES ($1, $2, $3)")
            .bind(account)
            .bind(uid)
            .bind(name)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query_scalar(
            "INSERT INTO account_providers \
                 (user_id, provider, encrypted_refresh_token, account_id) \
             VALUES ($1, 'anthropic', 'x', $2) RETURNING id",
        )
        .bind(uid)
        .bind(account)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn token(pool: &sqlx::PgPool, sid: &str, provider: uuid::Uuid, revoked: bool, age: i32) {
        sqlx::query(
            "INSERT INTO session_tokens \
                 (token_hash, session_id, account_id, created_at, revoked_at) \
             VALUES ($1, $2, $3, now() - make_interval(mins => $4), \
                     CASE WHEN $5 THEN now() END)",
        )
        .bind(format!("th-{}", uuid::Uuid::new_v4()))
        .bind(sid)
        .bind(provider)
        .bind(age)
        .bind(revoked)
        .execute(pool)
        .await
        .unwrap();
    }

    /// An ended session's tokens are all revoked; it still names its account,
    /// and a live token wins over a newer revoked one.
    #[tokio::test]
    async fn an_ended_session_keeps_its_account_name() {
        let Some(url) =
            cctui_server_kernel::test_support::db_url("an_ended_session_keeps_its_account_name")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("u-{uid}"))
            .bind(format!("k-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        let ended = format!("ended-{}", uuid::Uuid::new_v4());
        let mixed = format!("mixed-{}", uuid::Uuid::new_v4());
        for (sid, status) in [(&ended, "ended"), (&mixed, "active")] {
            sqlx::query(
                "INSERT INTO sessions (id, machine_id, user_id, working_dir, status) \
                 VALUES ($1, 'm', $2, '/w', $3)",
            )
            .bind(sid)
            .bind(uid)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        }
        let old = account_on(&pool, uid, &format!("old-{uid}")).await;
        let new = account_on(&pool, uid, &format!("new-{uid}")).await;
        token(&pool, &ended, old, true, 10).await;
        token(&pool, &ended, new, true, 5).await;
        token(&pool, &mixed, old, false, 10).await;
        token(&pool, &mixed, new, true, 5).await;

        let rows: Vec<(String, String)> = sqlx::query_as(super::ACCOUNT_NAMES_SQL)
            .bind(vec![ended.clone(), mixed.clone()])
            .fetch_all(&pool)
            .await
            .unwrap();
        let names: std::collections::HashMap<String, String> = rows.into_iter().collect();
        assert_eq!(names.get(&ended), Some(&format!("new-{uid}")), "newest revoked token");
        assert_eq!(names.get(&mixed), Some(&format!("old-{uid}")), "the live token wins");
    }

    /// A session the daemon discovered rather than launched carries the marker
    /// in its metadata; the list's own SELECT -> item mapping has to surface it
    /// as a typed origin, since that is what keeps the TUI's automatic paths off
    /// someone else's `claude --bg` job.
    #[tokio::test]
    async fn a_discovered_job_lists_with_a_foreign_origin() {
        let Some(url) = cctui_server_kernel::test_support::db_url(
            "a_discovered_job_lists_with_a_foreign_origin",
        ) else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = uuid::Uuid::new_v4();
        let machine = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("u-{uid}"))
            .bind(format!("k-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(uid)
            .bind(format!("mk-{machine}"))
            .execute(&pool)
            .await
            .unwrap();

        let cases = [
            (serde_json::json!({"origin": "foreign"}), cctui_proto::api::SessionOrigin::Foreign),
            (serde_json::json!({"origin": "fleet"}), cctui_proto::api::SessionOrigin::Fleet),
            // No marker at all: an older row, or one registered before the
            // daemon published an origin. Ours until proven otherwise.
            (serde_json::json!({}), cctui_proto::api::SessionOrigin::Fleet),
            (serde_json::json!({"origin": "nonsense"}), cctui_proto::api::SessionOrigin::Fleet),
        ];
        for (metadata, want) in cases {
            let sid = format!("cct1266-{}", uuid::Uuid::new_v4());
            sqlx::query(
                "INSERT INTO sessions \
                 (id, machine_id, machine_uuid, user_id, working_dir, status, metadata) \
                 VALUES ($1, $2, $2, $3, '/w', 'active', $4)",
            )
            .bind(&sid)
            .bind(machine)
            .bind(uid)
            .bind(&metadata)
            .execute(&pool)
            .await
            .unwrap();

            let sql = format!("{} WHERE s.id = $1", super::DB_SESSION_SELECT);
            let row = sqlx::query_as::<_, super::DbSession>(sqlx::AssertSqlSafe(sql))
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();
            let item = super::db_list_item(row);
            assert_eq!(item.origin, want, "metadata {metadata} should list as {want:?}");
            assert_eq!(item.origin.is_foreign(), want.is_foreign());
        }
    }

    #[tokio::test]
    async fn conversation_page_counts_the_limit_against_renderable_rows() {
        let Some((pool, sid)) =
            seeded_session("conversation_page_counts_the_limit_against_renderable_rows").await
        else {
            return;
        };
        let page = |limit, before, order| {
            let params =
                super::ConversationQuery { limit: Some(limit), before, after: None, order };
            let pool = pool.clone();
            let sid = sid.clone();
            async move { super::renderable_rows(&pool, &sid, "claude-code", &params).await.unwrap() }
        };

        let newest = page(1, None, super::ConversationOrder::Desc).await;
        assert_eq!(contents(&newest), ["four"]);

        let tail = page(3, None, super::ConversationOrder::Desc).await;
        assert_eq!(contents(&tail), ["four", "three", "two"]);

        let rest = page(3, Some(tail.last().unwrap().0), super::ConversationOrder::Desc).await;
        assert_eq!(contents(&rest), ["one"], "a short page means the transcript is exhausted");

        let head = page(2, None, super::ConversationOrder::Asc).await;
        assert_eq!(contents(&head), ["one", "two"]);

        let all = super::renderable_rows(
            &pool,
            &sid,
            "claude-code",
            &super::ConversationQuery::default(),
        )
        .await
        .unwrap();
        assert_eq!(contents(&all), ["four", "three", "two", "one"], "unlimited fetch, query order");
    }

    #[test]
    fn last_message_sql_probes_once_per_session_under_the_partial_index() {
        let sql = super::LAST_MESSAGE_SQL;
        let migration =
            include_str!("../../../../migrations/118_stream_events_latest_message.up.sql");

        assert!(
            migration.contains("WHERE event_type = 'message'"),
            "migration 118 no longer carries the predicate this query is written against"
        );
        assert!(
            sql.contains("event_type = 'message'"),
            "the query must repeat the index predicate character for character"
        );
        assert!(
            sql.contains("JOIN LATERAL") && sql.contains("LIMIT 1"),
            "the per-session LIMIT 1 is what makes each session one index probe"
        );
        assert!(
            !sql.contains("DISTINCT ON"),
            "DISTINCT ON reads every message row of every listed session"
        );
        assert!(
            sql.contains(
                "event_type = 'message' \
                 AND COALESCE(se.payload->>'role', '') NOT IN ('turn_annotation', 'system_marker')"
            ),
            "the role filter must stay a residual ANDed onto the index predicate"
        );
    }

    #[test]
    fn sql_prefix_preview_matches_the_full_text_preview() {
        let n = 400;
        assert!(super::LAST_MESSAGE_SQL.contains(&format!("ELSE {n} END")));
        let inputs = [
            String::new(),
            "short message".to_owned(),
            "line one\n\n  line two".to_owned(),
            "x".repeat(200),
            "x".repeat(201),
            "é".repeat(400),
            "word ".repeat(80),
            "y".repeat(50_000),
            format!("{}\n{}", "a".repeat(399), "b".repeat(10_000)),
        ];
        for full in inputs {
            let prefix: String = full.chars().take(n).collect();
            let cut = full.chars().count() > n;
            assert_eq!(
                super::preview_last_message(&prefix, cut),
                normalize_last_message(&full),
                "{} chars",
                full.len()
            );
        }
    }

    #[test]
    fn a_long_session_context_never_previews_raw() {
        let context = format!(
            "<cctui-session-context>\nsession: lane\n{}\n</cctui-session-context>\n\n",
            "rule line\n".repeat(600)
        );
        let full = format!("{context}fix the preview");
        assert!(full.chars().count() > 400);
        assert_eq!(super::preview_last_message(&full, false), "fix the preview");

        let head: String = full.chars().take(400).collect();
        assert_eq!(super::preview_last_message(&head, true), "", "cut inside the wrapper");
        let wrapper_only: String = full.chars().take(context.chars().count()).collect();
        assert_eq!(super::preview_last_message(&wrapper_only, true), "");

        let stacked = format!(
            "{context}<cctui-previous-conversation session=\"a\">\nolder\n\
             </cctui-previous-conversation>\n\nnext ask"
        );
        assert_eq!(super::preview_last_message(&stacked, false), "next ask");
    }

    #[test]
    fn a_message_of_another_agent_previews_its_sender_and_words() {
        let peer = "<cctui-peer-message from=\"s1\" from-name=\"lead (codex on box)\">\n\
                    use the\nblue one\n</cctui-peer-message>";
        assert_eq!(super::preview_last_message(peer, false), "lead: use the blue one");
        let old = "<cross-session-message from=\"s1\">\nhi\n</cross-session-message>";
        assert_eq!(super::preview_last_message(old, false), "s1: hi");
        let room = "<cctui-room name=\"ops\" from=\"bob (remote)\">\nhi\n</cctui-room>";
        assert_eq!(super::preview_last_message(room, false), "bob: hi");
        let cut = "<cctui-peer-message from=\"s1\" from-name=\"lead\">\nand so on";
        assert_eq!(super::preview_last_message(cut, true), "lead: and so on…");
        let quoted = "what is <cctui-peer-message from=\"s1\"> for?";
        assert_eq!(super::preview_last_message(quoted, false), quoted);
    }

    #[test]
    fn an_unclosed_wrapper_previews_empty_only_when_cut() {
        let unclosed = format!("<cctui-session-context>\nsession: lane\n{}", "x ".repeat(300));
        assert_eq!(super::preview_last_message(&unclosed, true), "");
        assert_eq!(
            super::preview_last_message(&unclosed, false),
            normalize_last_message(&unclosed),
            "a whole message is shown as written"
        );
        let after_block = format!(
            "<cctui-session-context>ctx</cctui-session-context>\n<previous-conversation>\n{}",
            "y".repeat(500)
        );
        assert_eq!(super::preview_last_message(&after_block, true), "");
        let html = format!("<div>{}</div>", "z".repeat(500));
        assert!(super::preview_last_message(&html, true).starts_with("<div>"));
    }

    #[tokio::test]
    async fn last_message_sql_ships_enough_to_strip_a_long_wrapper() {
        let Some((pool, sid)) = seeded_session("last_message_sql_long_wrapper").await else {
            return;
        };
        let context = format!(
            "\n<cctui-session-context>\n{}\n</cctui-session-context>\n\n",
            "session: lane ".repeat(500)
        );
        let (pool, sid) = (&pool, &sid);
        let preview = move |text: String| async move {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', $2)",
            )
            .bind(sid)
            .bind(serde_json::json!({"role": "user", "text": text}))
            .execute(pool)
            .await
            .unwrap();
            let rows: Vec<super::LastMessageRow> = sqlx::query_as(super::LAST_MESSAGE_SQL)
                .bind(vec![sid.clone()])
                .fetch_all(pool)
                .await
                .unwrap();
            super::preview_last_message(rows[0].1.as_deref().unwrap(), rows[0].2.unwrap())
        };
        assert_eq!(preview(format!("{context}fix the preview")).await, "fix the preview");
        assert_eq!(
            preview(format!("{context}{}", "w".repeat(70_000))).await,
            format!("{}…", "w".repeat(200))
        );
        assert_eq!(
            preview(format!("<cctui-session-context>\n{}", "v ".repeat(40_000))).await,
            "",
            "a wrapper unclosed past the prefix"
        );

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(sid).execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn last_message_sql_returns_a_bounded_preview_not_the_payload() {
        let Some((pool, sid)) = seeded_session("last_message_sql_bounded_preview").await else {
            return;
        };
        let rows: Vec<super::LastMessageRow> = sqlx::query_as(super::LAST_MESSAGE_SQL)
            .bind(vec![sid.clone()])
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(rows[0].1.as_deref(), Some("hidden c"));
        assert_eq!(rows[0].2, Some(false));

        for (payload, want) in [
            (serde_json::json!({"role": "user", "text": 5, "content": "fallback"}), "fallback"),
            (serde_json::json!({"role": "assistant", "text": "z".repeat(90_000)}), ""),
        ] {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', $2)",
            )
            .bind(&sid)
            .bind(&payload)
            .execute(&pool)
            .await
            .unwrap();
            let rows: Vec<super::LastMessageRow> = sqlx::query_as(super::LAST_MESSAGE_SQL)
                .bind(vec![sid.clone()])
                .fetch_all(&pool)
                .await
                .unwrap();
            let body = rows[0].1.clone().unwrap();
            if want.is_empty() {
                assert_eq!(body.chars().count(), 400);
                assert_eq!(rows[0].2, Some(true));
            } else {
                assert_eq!(body, want);
            }
        }

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.unwrap();
    }

    #[tokio::test]
    async fn turn_annotations_and_markers_never_become_the_preview() {
        let Some((pool, sid)) = seeded_session("last_message_skips_annotations").await else {
            return;
        };
        let (pool, sid) = (&pool, &sid);
        let insert = move |payload: serde_json::Value| async move {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', $2)",
            )
            .bind(sid)
            .bind(payload)
            .execute(pool)
            .await
            .unwrap();
        };
        let preview = move || async move {
            let rows: Vec<super::LastMessageRow> = sqlx::query_as(super::LAST_MESSAGE_SQL)
                .bind(vec![sid.clone()])
                .fetch_all(pool)
                .await
                .unwrap();
            rows[0].1.clone()
        };
        let annotation = |name: &str, text: &str| serde_json::json!({"role": "turn_annotation", "annotation": name, "text": text});
        let marker = |name: &str, text: &str| serde_json::json!({"role": "system_marker", "marker": name, "text": text});
        for payload in [
            serde_json::json!({"role": "assistant", "text": "the real reply"}),
            annotation("turn_duration", "turn_duration:3752"),
            annotation("stop_hook_summary", "stop_hook_summary"),
            annotation("file_history", "file_history:snapshot"),
            marker("permission-mode", "mode: normal"),
            marker("queue-operation", "enqueue: next"),
        ] {
            insert(payload).await;
        }
        assert_eq!(preview().await.as_deref(), Some("the real reply"));

        insert(serde_json::json!({"id": "c1", "type": "agentMessage", "text": "No findings."}))
            .await;
        assert_eq!(preview().await.as_deref(), Some("No findings."), "a role-less codex reply");
        insert(annotation("turn_duration", "turn_duration:12")).await;
        assert_eq!(preview().await.as_deref(), Some("No findings."));

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(sid).execute(pool).await.unwrap();
    }

    #[test]
    fn transcript_hits_attach_seq_and_leave_id_only_matches_none() {
        let mut sessions = vec![bare_session("s-transcript"), bare_session("s-id-only")];
        let rows =
            vec![("s-transcript".to_owned(), "the quick brown fox jumps".to_owned(), 4242_i64)];

        let terms = [("brown".to_owned(), super::Anchor::Word)];
        super::attach_transcript_hits(&mut sessions, rows, &terms);

        assert_eq!(sessions[0].match_seq, Some(4242));
        assert!(sessions[0].match_snippet.as_deref().unwrap().contains("brown"));

        assert_eq!(sessions[1].match_seq, None);
        assert_eq!(sessions[1].match_snippet, None);
    }

    #[tokio::test]
    async fn context_counts_cover_delivered_rules_and_held_memories_only() {
        let Some(url) = cctui_server_kernel::test_support::db_url("context_counts_cover_delivered")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("u-{uid}"))
            .bind(format!("k-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for kind in ["memory", "memory", "prompt"] {
            let id: uuid::Uuid = sqlx::query_scalar(
                "INSERT INTO context_items (user_id, kind, name, title) \
                 VALUES ($1, $2, $3, 't') RETURNING id",
            )
            .bind(uid)
            .bind(kind)
            .bind(format!("n-{}", uuid::Uuid::new_v4()))
            .fetch_one(&pool)
            .await
            .unwrap();
            ids.push(id);
        }
        let (full, rules_only, empty, absent) = (
            format!("cc-full-{uid}"),
            format!("cc-rules-{uid}"),
            format!("cc-empty-{uid}"),
            format!("cc-absent-{uid}"),
        );
        for (key, item_ids, rules) in [
            (&full, ids.clone(), serde_json::json!([{}, {}])),
            (&rules_only, Vec::new(), serde_json::json!([{}])),
            (&empty, vec![ids[2]], serde_json::json!([])),
        ] {
            sqlx::query(
                "INSERT INTO session_context (spawn_key, item_ids, rules) VALUES ($1, $2, $3)",
            )
            .bind(key)
            .bind(&item_ids)
            .bind(sqlx::types::Json(rules))
            .execute(&pool)
            .await
            .unwrap();
        }

        let counts = super::fetch_context_counts(
            &pool,
            &[full.clone(), rules_only.clone(), empty.clone(), absent.clone()],
        )
        .await
        .unwrap();

        let c = |rules, memories| cctui_proto::api::ContextCounts { rules, memories };
        assert_eq!(counts.get(&full), Some(&c(2, 2)), "prompts are not counted");
        assert_eq!(counts.get(&rules_only), Some(&c(1, 0)));
        assert_eq!(counts.get(&empty), None, "nothing to show is left out");
        assert_eq!(counts.get(&absent), None);

        sqlx::query("DELETE FROM session_context WHERE spawn_key = ANY($1)")
            .bind(vec![full, rules_only, empty])
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.unwrap();
    }

    type TotalsRow = (String, Option<String>, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

    async fn recomputed_totals(pool: &sqlx::PgPool, sid: &str) -> Vec<TotalsRow> {
        let mut rows: Vec<TotalsRow> = sqlx::query_as(
            "SELECT session_id, model, \
                    SUM(input_tokens)::bigint, SUM(output_tokens)::bigint, \
                    SUM(cache_read_tokens)::bigint, SUM(cache_creation_tokens)::bigint \
             FROM session_token_usage WHERE session_id = ANY($1) \
             GROUP BY session_id, model",
        )
        .bind(vec![sid.to_owned()])
        .fetch_all(pool)
        .await
        .unwrap();
        rows.sort();
        rows
    }

    async fn trigger_totals(pool: &sqlx::PgPool, sid: &str) -> Vec<TotalsRow> {
        let mut rows: Vec<TotalsRow> = sqlx::query_as(super::SESSION_TOTALS_SQL)
            .bind(vec![sid.to_owned()])
            .fetch_all(pool)
            .await
            .unwrap();
        rows.retain(|r| r.2 != Some(0) || r.3 != Some(0) || r.4 != Some(0) || r.5 != Some(0));
        rows.sort();
        rows
    }

    #[tokio::test]
    async fn trigger_totals_equal_a_recomputed_sum() {
        let Some((pool, sid)) = seeded_session("trigger_totals_equal_a_recomputed_sum").await
        else {
            return;
        };
        let insert = |mid: &'static str, model: Option<&'static str>, n: i64| {
            let pool = pool.clone();
            let sid = sid.clone();
            async move {
                sqlx::query(
                    "INSERT INTO session_token_usage (session_id, message_id, model, \
                     input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens) \
                     VALUES ($1, $2, $3, $4, $4 * 2, $4 * 3, $4 * 4) \
                     ON CONFLICT (session_id, message_id) DO NOTHING",
                )
                .bind(&sid)
                .bind(mid)
                .bind(model)
                .bind(n)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        insert("a", Some("opus"), 1).await;
        insert("b", Some("opus"), 10).await;
        insert("c", Some("haiku"), 100).await;
        insert("d", None, 1000).await;
        insert("e", None, 5).await;
        insert("b", Some("opus"), 999_999).await;
        assert_eq!(trigger_totals(&pool, &sid).await, recomputed_totals(&pool, &sid).await);

        sqlx::query(
            "UPDATE session_token_usage SET model = 'haiku', input_tokens = 7 \
             WHERE session_id = $1 AND message_id = 'a'",
        )
        .bind(&sid)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM session_token_usage WHERE session_id = $1 AND message_id = 'd'")
            .bind(&sid)
            .execute(&pool)
            .await
            .unwrap();
        let totals = trigger_totals(&pool, &sid).await;
        assert_eq!(totals, recomputed_totals(&pool, &sid).await);
        assert!(totals.iter().any(|r| r.1.is_none()), "NULL-model rows round-trip as None");

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.unwrap();
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM session_usage_totals WHERE session_id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn last_two_turns_are_the_newest_two_per_session() {
        let Some((pool, sid)) = seeded_session("last_two_turns_newest_two").await else {
            return;
        };
        let t0 = Utc::now() - Duration::hours(1);
        for n in 0..5_i64 {
            sqlx::query(
                "INSERT INTO session_token_usage (session_id, message_id, input_tokens, created_at) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&sid)
            .bind(format!("t{n}"))
            .bind(n)
            .bind(t0 + Duration::seconds(n))
            .execute(&pool)
            .await
            .unwrap();
        }
        let rows: Vec<(String, i64, i64, i64, chrono::DateTime<Utc>, i64)> =
            sqlx::query_as(super::LAST_TWO_TURNS_SQL)
                .bind(vec![sid.clone(), "no-such-session".to_owned()])
                .fetch_all(&pool)
                .await
                .unwrap();
        let got: Vec<(i64, i64)> = rows.iter().map(|r| (r.1, r.5)).collect();
        assert_eq!(got, [(4, 1), (3, 2)]);

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.unwrap();
    }

    struct UnreadFixture {
        pool: sqlx::PgPool,
        sid: String,
        uid: uuid::Uuid,
        clock: std::sync::atomic::AtomicI64,
    }

    impl UnreadFixture {
        async fn new(test_name: &str) -> Option<Self> {
            let (pool, sid) = seeded_session(test_name).await?;
            sqlx::query("DELETE FROM stream_events WHERE session_id = $1")
                .bind(&sid)
                .execute(&pool)
                .await
                .unwrap();
            let uid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
                .bind(&sid)
                .fetch_one(&pool)
                .await
                .unwrap();
            Some(Self { pool, sid, uid, clock: std::sync::atomic::AtomicI64::new(0) })
        }

        fn tick(&self) -> DateTime<Utc> {
            let n = self.clock.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            Utc::now() - Duration::hours(1) + Duration::seconds(n)
        }

        async fn push(&self, event_type: &str, mut payload: serde_json::Value) {
            let at = self.tick();
            payload["fixture_seq"] = at.timestamp_micros().into();
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload, created_at) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&self.sid)
            .bind(event_type)
            .bind(payload)
            .bind(at)
            .execute(&self.pool)
            .await
            .unwrap();
        }

        async fn say(&self, role: &str, text: &str) {
            self.push("message", serde_json::json!({ "role": role, "text": text })).await;
        }

        async fn tool(&self) {
            self.push("tool_use", serde_json::json!({ "tool": "Bash", "input": {} })).await;
            self.push("tool_use", serde_json::json!({ "tool_result": "ok" })).await;
        }

        async fn turn_done(&self) {
            self.push(
                "message",
                serde_json::json!({
                    "role": "turn_annotation", "annotation": "turn_duration",
                    "text": "turn_duration:1200",
                }),
            )
            .await;
        }

        async fn agent_state(&self, state: &str) {
            sqlx::query("UPDATE sessions SET agent_state = $2 WHERE id = $1")
                .bind(&self.sid)
                .bind(state)
                .execute(&self.pool)
                .await
                .unwrap();
        }

        async fn read_now(&self) {
            sqlx::query(
                "INSERT INTO session_reads (session_id, user_id, last_seen_at) VALUES ($1, $2, $3) \
                 ON CONFLICT (session_id, user_id) DO UPDATE SET last_seen_at = EXCLUDED.last_seen_at",
            )
            .bind(&self.sid)
            .bind(self.uid)
            .bind(self.tick())
            .execute(&self.pool)
            .await
            .unwrap();
        }

        /// The count both statements agree on.
        async fn unread(&self) -> i64 {
            let mut counts = Vec::new();
            for sql in [super::UNREAD_COUNT_SQL, super::UNREAD_COUNT_INDEXED_SQL] {
                let rows: Vec<(String, i64)> = sqlx::query_as(sql)
                    .bind(vec![self.sid.clone()])
                    .bind(self.uid)
                    .fetch_all(&self.pool)
                    .await
                    .unwrap();
                assert_eq!(rows.len(), 1);
                counts.push(rows[0].1);
            }
            assert_eq!(counts[0], counts[1], "the indexed count differs from the scan");
            counts[0]
        }

        async fn plan(&self, sql: &str) -> String {
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
                .bind(vec![self.sid.clone()])
                .bind(self.uid)
                .fetch_all(&self.pool)
                .await
                .unwrap()
                .join("\n")
        }

        async fn drop_session(self) {
            sqlx::query("DELETE FROM sessions WHERE id = $1")
                .bind(&self.sid)
                .execute(&self.pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn unread_counts_one_per_completed_turn() {
        let Some(f) = UnreadFixture::new("unread_counts_one_per_completed_turn").await else {
            return;
        };
        f.agent_state("idle").await;

        f.say("user", "run the checks").await;
        f.tool().await;
        f.turn_done().await;
        assert_eq!(f.unread().await, 0, "a tool-only turn leaves nothing to read");

        f.say("user", "now fix it").await;
        f.say("assistant", "looking").await;
        f.tool().await;
        f.say("assistant", "found it").await;
        f.tool().await;
        f.say("assistant", "fixed").await;
        f.turn_done().await;
        assert_eq!(f.unread().await, 1, "a multi-message turn reads as one");

        f.push("message", serde_json::json!({ "role": "system_marker", "text": "mode: plan" }))
            .await;
        f.push("message", serde_json::json!({ "role": "assistant_thinking", "text": "hmm" })).await;
        f.push(
            "message",
            serde_json::json!({ "role": "assistant", "text": "background done", "meta": true }),
        )
        .await;
        f.push("message", serde_json::json!({ "role": "assistant", "text": "  " })).await;
        f.push("message", serde_json::json!({ "role": "summary", "status_category": "done" }))
            .await;
        f.push("session_ended", serde_json::json!({ "reason": "exit" })).await;
        assert_eq!(f.unread().await, 1, "markers, system and meta lines never count");

        f.say("user", "and the docs").await;
        f.say("assistant", "updated the docs").await;
        f.say("user", "thanks").await;
        assert_eq!(f.unread().await, 2, "a user line closes the turn before it");

        f.drop_session().await;
    }

    #[tokio::test]
    async fn unread_waits_for_a_running_turn_to_end() {
        let Some(f) = UnreadFixture::new("unread_waits_for_a_running_turn_to_end").await else {
            return;
        };
        f.agent_state("working").await;
        f.say("user", "deploy").await;
        f.say("assistant", "building the image").await;
        assert_eq!(f.unread().await, 0, "mid-turn text is not a turn end");

        f.turn_done().await;
        assert_eq!(f.unread().await, 1, "the turn_duration annotation closes it");

        f.say("user", "status?").await;
        f.say("assistant", "deployed").await;
        assert_eq!(f.unread().await, 1);
        f.agent_state("idle").await;
        assert_eq!(f.unread().await, 2, "an idle agent's last reply ends its turn");

        f.drop_session().await;
    }

    #[tokio::test]
    async fn reading_clears_unread_until_the_next_turn_ends() {
        let Some(f) = UnreadFixture::new("reading_clears_unread").await else {
            return;
        };
        f.agent_state("idle").await;
        f.say("user", "one").await;
        f.say("assistant", "first answer").await;
        f.say("user", "two").await;
        f.say("assistant", "second answer").await;
        assert_eq!(f.unread().await, 2);

        f.read_now().await;
        assert_eq!(f.unread().await, 0);

        f.say("user", "three").await;
        f.tool().await;
        f.say("assistant", "third answer").await;
        assert_eq!(f.unread().await, 1);

        f.drop_session().await;
    }

    #[test]
    fn the_unread_branches_keep_the_turn_index_predicates() {
        let norm = |sql: &str| {
            sql.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("( ", "(")
                .replace(" )", ")")
        };
        let migration =
            norm(include_str!("../../../cctui-server/schema/0039_unread_turn_indexes.sql"));
        for (index, predicate) in [
            ("idx_stream_events_unread_reply", unread_reply!()),
            ("idx_stream_events_unread_boundary", unread_boundary!()),
        ] {
            let predicate = norm(&predicate.replace("se.", ""));
            let def = migration.split(index).nth(1).unwrap();
            assert!(def.contains(&format!("WHERE {predicate};")), "{index}: {predicate}");
        }
    }

    #[tokio::test]
    async fn unread_counts_walk_only_the_turn_indexes_past_the_last_read() {
        let Some(f) = UnreadFixture::new("unread_walks_the_turn_indexes").await else {
            return;
        };
        assert!(super::unread_indexes_ready(&f.pool).await, "the migration indexes a small table");
        f.agent_state("idle").await;
        f.say("user", "one").await;
        f.say("assistant", "first answer").await;
        f.read_now().await;
        f.say("user", "two").await;
        f.push("message", serde_json::json!({ "role": "assistant_thinking", "text": "hmm" })).await;
        f.say("assistant", "second answer").await;
        assert_eq!(f.unread().await, 1);

        let plan = f.plan(super::UNREAD_COUNT_INDEXED_SQL).await;
        assert!(plan.contains("idx_stream_events_unread_reply"), "{plan}");
        for sql in [super::UNREAD_COUNT_SQL, super::UNREAD_COUNT_INDEXED_SQL] {
            let plan = f.plan(sql).await;
            let walks: Vec<&str> = plan
                .lines()
                .filter(|l| l.contains("Index Cond") && l.contains("created_at"))
                .collect();
            assert!(!walks.is_empty(), "{plan}");
            assert!(
                walks.iter().all(|l| l.contains("created_at > COALESCE(sr.last_seen_at")),
                "the walk must stop at the last read: {plan}"
            );
        }

        f.drop_session().await;
    }

    #[tokio::test]
    async fn unread_count_stops_at_the_cap() {
        let Some(f) = UnreadFixture::new("unread_count_stops_at_the_cap").await else {
            return;
        };
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, created_at) \
             SELECT $1, 'message', \
                    jsonb_build_object('role', CASE g % 2 WHEN 0 THEN 'user' ELSE 'assistant' END, \
                                       'text', g::text), \
                    now() - interval '1 hour' + g * interval '1 second' \
             FROM generate_series(1, 1000) g",
        )
        .bind(&f.sid)
        .execute(&f.pool)
        .await
        .unwrap();
        let n = f.unread().await;
        assert!((100..=200).contains(&n), "the scan window bounds the count: {n}");
        assert_eq!(super::cap_unread(n), 99);

        f.drop_session().await;
    }

    #[tokio::test]
    async fn page_usage_reads_the_page_span_plus_a_bounded_lookback() {
        let Some((pool, sid)) = seeded_session("page_usage_bounded").await else {
            return;
        };
        let t0 = Utc::now() - Duration::hours(3);
        for n in 0..200_i64 {
            sqlx::query(
                "INSERT INTO session_token_usage (session_id, message_id, input_tokens, \
                 cache_read_tokens, created_at) VALUES ($1, $2, 10, $3, $4)",
            )
            .bind(&sid)
            .bind(format!("m{n:03}"))
            .bind(n * 100)
            .bind(t0 + Duration::seconds(n))
            .execute(&pool)
            .await
            .unwrap();
        }
        let page: Vec<String> = (150..160).map(|n| format!("m{n:03}")).collect();

        let rows = super::page_usage_rows(&pool, &sid, &page).await.unwrap();

        let limit = page.len() + usize::try_from(super::USAGE_LOOKBACK).unwrap();
        assert_eq!(rows.len(), limit, "page span plus lookback, not the whole session");
        let ids: std::collections::HashSet<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        assert!(page.iter().all(|m| ids.contains(m.as_str())));
        assert!(ids.contains("m149"), "the previous turn of the stream is read");
        assert!(!ids.contains("m000") && !ids.contains("m199"));
        assert!(super::page_usage_rows(&pool, &sid, &[]).await.unwrap().is_empty());

        sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&sid).execute(&pool).await.unwrap();
    }

    fn conv_filters_of(q: &str) -> super::ConvSearchFilters {
        let root = cctui_query::parse(q);
        let mut raw = Vec::new();
        super::flatten_conv_query(&root, false, &mut raw);
        super::conv_filters(&raw)
    }

    fn conv_terms_of(q: &str) -> Vec<String> {
        super::ConvText::of(&cctui_query::parse(q)).terms.raw
    }

    /// The condition a query puts on the text, each probe written as its bind.
    fn conv_clause_of(q: &str) -> String {
        let clause = super::ConvText::of(&cctui_query::parse(q)).clause.unwrap_or_default();
        (0..9).fold(clause, |c, i| c.replace(&super::conv_text_probe(i), &format!("${}", i + 2)))
    }

    #[test]
    fn conversation_search_keeps_or_and_not() {
        assert_eq!(conv_clause_of("alpha beta"), "$2 AND $3");
        assert_eq!(conv_clause_of("alpha or beta"), "($2 OR $3)");
        assert_eq!(conv_clause_of("alpha -beta"), "$2 AND NOT ($3)");
        assert_eq!(conv_clause_of("(alpha or beta) gamma"), "($2 OR $3) AND $4");
        assert_eq!(conv_clause_of("not (alpha or beta)"), "NOT (($2 OR $3))");
        assert_eq!(conv_clause_of("role:user alpha"), "$2", "a property is no text");
        assert_eq!(conv_clause_of("-role:user"), "");
        assert_eq!(conv_clause_of("alpha beta or role:user"), "$2 AND $3", "properties narrow");
        assert_eq!(conv_terms_of("alpha -beta"), ["alpha", "beta"]);
    }

    #[test]
    fn conversation_search_ands_every_term_over_the_session_chunks() {
        let sql = super::ConvText::of(&cctui_query::parse("alpha beta gamma")).sql();
        assert_eq!(sql.matches("c.body ILIKE $").count(), 3);
        assert!(sql.contains("$2") && sql.contains("$3") && sql.contains("$4"));
        assert_eq!(sql.matches(" AND EXISTS ").count(), 2, "terms are ANDed per event: {sql}");
        assert_eq!(sql.matches("c.event_id = e.id").count(), 3, "each probe is the event's own");
        assert!(!sql.contains("search_text"), "{sql}");
        assert!(sql.contains("WHERE e.session_id = $1"), "the hit list never leaves the session");
        assert!(sql.ends_with("ORDER BY e.id ASC LIMIT $7"), "oldest first: {sql}");
        assert!(sql.contains("WHERE e.session_id = $1 AND e.id > $8 AND e.id <= $9"), "{sql}");

        let none = super::ConvText::of(&cctui_query::parse("role:user")).sql();
        assert!(none.contains("AND (TRUE)"));
        assert!(none.contains("e.id > $5 AND e.id <= $6"), "{none}");
        assert!(none.ends_with("ORDER BY e.id ASC LIMIT $4"));
    }

    #[test]
    fn conversation_search_reads_role_tool_and_date_clauses() {
        let f = conv_filters_of("role:user foo");
        assert_eq!(f.roles, ["user"]);
        assert_eq!(conv_terms_of("role:user foo"), ["foo"]);

        let f = conv_filters_of("type:tool,result rm");
        assert_eq!(f.roles, ["tool", "result"]);

        let f = conv_filters_of("-role:thinking");
        assert_eq!(f.not_roles, ["thinking"]);
        assert!(f.roles.is_empty());

        let f = conv_filters_of("tool:Bash rm");
        assert_eq!(f.tools, ["Bash"]);
        assert_eq!(conv_terms_of("tool:Bash rm"), ["rm"]);

        let f = conv_filters_of("after:2026-09-01 before:2026-09-30");
        assert_eq!(f.after.unwrap().to_rfc3339(), "2026-09-01T00:00:00+00:00");
        assert_eq!(f.before.unwrap().to_rfc3339(), "2026-09-30T00:00:00+00:00");

        assert_eq!(conv_filters_of("pinned:true").pinned, Some(true));
        assert_eq!(conv_filters_of("pinned:false").pinned, Some(false));
        assert_eq!(conv_filters_of("foo").pinned, None);
    }

    #[test]
    fn conversation_search_filters_accept_only_matching_events() {
        let pins: std::collections::HashSet<i64> = std::iter::once(7).collect();

        let f = conv_filters_of("role:user");
        assert!(f.accepts("user", None, 1, &pins));
        assert!(!f.accepts("assistant", None, 1, &pins));

        let f = conv_filters_of("tool:mcp__github__*");
        assert!(f.accepts("mcp", Some("mcp__github__create_issue"), 1, &pins));
        assert!(!f.accepts("tool", Some("Bash"), 1, &pins));

        let f = conv_filters_of("tool:bash");
        assert!(f.accepts("tool", Some("Bash"), 1, &pins), "tool ids match case-insensitively");

        let f = conv_filters_of("pinned:true");
        assert!(f.accepts("assistant", None, 7, &pins));
        assert!(!f.accepts("assistant", None, 8, &pins));

        assert!(
            !conv_filters_of("foo").accepts("", None, 1, &pins),
            "a row that normalises to nothing renderable is never a hit"
        );
    }

    const fn search_page(limit: i64, uid: Option<uuid::Uuid>) -> super::SearchPage {
        super::SearchPage {
            limit,
            offset: 0,
            cursor: None,
            uid,
            exclude_dispatched: false,
            started_by: super::StartedBy::All,
        }
    }

    #[derive(Clone, Copy)]
    struct Seed<'a> {
        id: &'a str,
        machine: uuid::Uuid,
        parent: Option<&'a str>,
        pinned: bool,
        relation: Option<&'a str>,
        minutes_ago: i64,
    }

    impl<'a> Seed<'a> {
        const fn on(id: &'a str, machine: uuid::Uuid, minutes_ago: i64) -> Self {
            Self { id, machine, parent: None, pinned: false, relation: None, minutes_ago }
        }
    }

    async fn search_owner(test_name: &str) -> Option<(sqlx::PgPool, uuid::Uuid)> {
        let url = cctui_server_kernel::test_support::db_url(test_name)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("u-{uid}"))
            .bind(format!("k-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        Some((pool, uid))
    }

    async fn add_machine(pool: &sqlx::PgPool, uid: uuid::Uuid, kind: &str) -> uuid::Uuid {
        let machine = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO machines (id, user_id, name, key_hash, kind) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(machine)
        .bind(uid)
        .bind(format!("m-{machine}"))
        .bind(format!("mk-{machine}"))
        .bind(kind)
        .execute(pool)
        .await
        .unwrap();
        machine
    }

    async fn add_session(pool: &sqlx::PgPool, uid: uuid::Uuid, dir: &str, seed: Seed<'_>) {
        let metadata = seed
            .relation
            .map_or_else(|| serde_json::json!({}), |r| serde_json::json!({"relation": r}));
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             parent_id, pinned, metadata, registered_at) \
             VALUES ($1, $2, $2, $3, $4, 'active', $5, $6, $7, \
                     now() - make_interval(mins => $8::int))",
        )
        .bind(seed.id)
        .bind(seed.machine)
        .bind(uid)
        .bind(dir)
        .bind(seed.parent)
        .bind(seed.pinned)
        .bind(metadata)
        .bind(i32::try_from(seed.minutes_ago).unwrap())
        .execute(pool)
        .await
        .unwrap();
    }

    async fn drop_owner(pool: &sqlx::PgPool, uid: uuid::Uuid) {
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM machines WHERE user_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            sqlx::query(sql).bind(uid).execute(pool).await.unwrap();
        }
    }

    async fn search_pages(
        pool: &sqlx::PgPool,
        q: &str,
        mut page: super::SearchPage,
    ) -> (Vec<Vec<String>>, Option<cctui_proto::api::SearchTotal>) {
        let root = cctui_query::parse(q);
        let mut pages = Vec::new();
        let mut total = None;
        loop {
            let found = super::scan_matches(pool, &root, None, &page).await.unwrap();
            assert!(!found.partial, "{q}: no timeout");
            if pages.is_empty() {
                total = found.total;
            } else {
                assert_eq!(found.total, None, "{q}: only the first page counts");
            }
            pages.push(found.rows.into_iter().map(|r| r.id).collect::<Vec<_>>());
            let Some(next) = found.next_cursor else { break };
            page.cursor = super::parse_search_cursor(&next);
        }
        (pages, total)
    }

    fn sorted(pages: &[Vec<String>]) -> Vec<String> {
        let mut ids: Vec<String> = pages.concat();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn excluding_dispatched_sessions_keeps_pages_full_and_pinned_rows() {
        let Some((pool, uid)) = search_owner("search_exclude_dispatched").await else {
            return;
        };
        let own = add_machine(&pool, uid, "persistent").await;
        let dispatch = add_machine(&pool, uid, "dispatch").await;
        let ephemeral = add_machine(&pool, uid, "ephemeral").await;
        let token = format!("zq{}", uuid::Uuid::new_v4().simple());
        let dir = format!("/w/{token}");
        let id = |n: &str| format!("{token}-{n}");
        let (p1, p2, p3, d1, d2, e1, kid, fup) =
            (id("p1"), id("p2"), id("p3"), id("d1"), id("d2"), id("e1"), id("kid"), id("fup"));
        let seeds = [
            Seed::on(&d1, dispatch, 1),
            Seed::on(&p1, own, 2),
            Seed { pinned: true, ..Seed::on(&d2, dispatch, 3) },
            Seed::on(&e1, ephemeral, 4),
            Seed { parent: Some(&d1), ..Seed::on(&kid, own, 5) },
            Seed::on(&p2, own, 6),
            Seed { parent: Some(&d1), relation: Some("followup"), ..Seed::on(&fup, own, 7) },
            Seed::on(&p3, own, 8),
        ];
        for seed in seeds {
            add_session(&pool, uid, &dir, seed).await;
        }

        let all = SearchPageOpts { limit: 2, uid, exclude: false };
        let (pages, total) = search_pages(&pool, &token, all.page()).await;
        assert_eq!(pages.concat().len(), 8, "{pages:?}");
        assert_eq!(total, Some(cctui_proto::api::SearchTotal { count: 8, at_least: false }));

        let kept = SearchPageOpts { exclude: true, ..all };
        let (pages, total) = search_pages(&pool, &token, kept.page()).await;
        let mut want = vec![p1, p2, p3, d2, fup];
        want.sort();
        assert_eq!(sorted(&pages), want, "{pages:?}");
        assert!(pages[..pages.len() - 1].iter().all(|p| p.len() == 2), "full pages: {pages:?}");
        assert_eq!(total, Some(cctui_proto::api::SearchTotal { count: 5, at_least: false }));

        sqlx::query("UPDATE sessions SET status = 'archived' WHERE user_id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        let mut browsed = Vec::new();
        let mut page = kept.page();
        loop {
            let found = super::browse_archive(&pool, &page).await.unwrap();
            assert!(found.rows.len() == 2 || found.next_cursor.is_none(), "full browse pages");
            browsed.extend(found.rows.into_iter().map(|r| r.id));
            let Some(next) = found.next_cursor else { break };
            page.cursor = super::parse_search_cursor(&next);
        }
        browsed.sort();
        assert_eq!(browsed, want, "the archive browse drops the same rows");

        drop_owner(&pool, uid).await;
    }

    #[tokio::test]
    async fn the_archive_browse_lists_the_most_recently_archived_first() {
        let Some((pool, uid)) = search_owner("archive_browse_by_archived_at").await else {
            return;
        };
        let own = add_machine(&pool, uid, "persistent").await;
        let token = format!("zq{}", uuid::Uuid::new_v4().simple());
        let dir = format!("/w/{token}");
        let id = |n: &str| format!("{token}-{n}");
        let (old, legacy, recent) = (id("old"), id("legacy"), id("recent"));
        for (sid, minutes_ago) in [(&old, 600), (&legacy, 30), (&recent, 5)] {
            add_session(&pool, uid, &dir, Seed::on(sid, own, minutes_ago)).await;
        }
        sqlx::query("UPDATE sessions SET status = 'archived' WHERE user_id = $1")
            .bind(uid)
            .execute(&pool)
            .await
            .unwrap();
        for (sid, archived) in [(&old, Some(1)), (&recent, Some(20)), (&legacy, None)] {
            sqlx::query(
                "UPDATE sessions SET archived_at = now() - make_interval(mins => $2::int) \
                 WHERE id = $1",
            )
            .bind(sid)
            .bind(archived)
            .execute(&pool)
            .await
            .unwrap();
        }

        let mut page = SearchPageOpts { limit: 2, uid, exclude: false }.page();
        let mut pages: Vec<Vec<String>> = Vec::new();
        loop {
            let found = super::browse_archive(&pool, &page).await.unwrap();
            pages.push(found.rows.into_iter().map(|r| r.id).collect());
            let Some(next) = found.next_cursor else { break };
            page.cursor = super::parse_search_cursor(&next);
        }
        assert_eq!(pages, [vec![old, recent], vec![legacy]]);

        drop_owner(&pool, uid).await;
    }

    #[tokio::test]
    async fn a_listed_archived_row_carries_its_archive_time() {
        let Some((pool, uid)) = search_owner("list_item_archived_at").await else {
            return;
        };
        let own = add_machine(&pool, uid, "persistent").await;
        let sid = format!("zq{}-archived", uuid::Uuid::new_v4().simple());
        add_session(&pool, uid, "/w", Seed::on(&sid, own, 60)).await;
        let archived_at: DateTime<Utc> = sqlx::query_scalar(
            "UPDATE sessions SET status = 'archived', archived_at = now() - interval '7 minutes' \
             WHERE id = $1 RETURNING archived_at",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();

        let sql = format!("{} WHERE s.id = $1", super::DB_SESSION_SELECT);
        let row = sqlx::query_as::<_, super::DbSession>(sqlx::AssertSqlSafe(sql))
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap();
        let item = super::db_list_item(row);
        assert_eq!(item.status, cctui_proto::models::SessionStatus::Archived);
        assert_eq!(item.archived_at, Some(archived_at));

        drop_owner(&pool, uid).await;
    }

    #[derive(Clone, Copy)]
    struct SearchPageOpts {
        limit: i64,
        uid: uuid::Uuid,
        exclude: bool,
    }

    impl SearchPageOpts {
        fn page(self) -> super::SearchPage {
            super::SearchPage {
                exclude_dispatched: self.exclude,
                ..search_page(self.limit, Some(self.uid))
            }
        }
    }

    #[test]
    fn no_search_sql_mentions_search_text() {
        let queries = [
            "fix",
            "\u{FB01}x",
            "\"a phrase\"",
            "*tail",
            "a b -c",
            "a OR b",
            "role:user tool:Bash after:2026-01-01",
            "title:x dir:y model:z -tag:t",
        ];
        let mut sqls: Vec<String> = queries.iter().map(|q| compile(q).0).collect();
        sqls.extend(queries.iter().map(|q| super::ConvText::of(&cctui_query::parse(q)).sql()));
        for n in 1..4 {
            sqls.push(snippet_sql(n));
        }
        for sql in sqls {
            assert!(!sql.contains("search_text"), "{sql}");
        }
    }

    #[tokio::test]
    async fn search_racer_cancel_stops_the_losing_statement() {
        let Some((pool, uid)) = search_owner("search_racer_cancel").await else {
            return;
        };
        let racer = super::Racer::default();
        assert!(!racer.cancel(&pool).await, "no backend enlisted yet");
        let started = std::time::Instant::now();
        let sleeper = async {
            let mut tx = pool.begin().await.unwrap();
            racer.enlist(&mut tx, std::time::Duration::from_secs(30)).await.unwrap();
            sqlx::query("SELECT pg_sleep(20)").execute(&mut *tx).await
        };
        let canceller = async {
            loop {
                let pid = racer.0.load(std::sync::atomic::Ordering::Relaxed);
                let sleeping: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE pid = $1 AND state = 'active' AND query LIKE '%pg_sleep%')",
                )
                .bind(pid)
                .fetch_one(&pool)
                .await
                .unwrap();
                if sleeping {
                    break;
                }
                assert!(started.elapsed() < std::time::Duration::from_secs(10), "never slept");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            racer.cancel(&pool).await
        };
        let (slept, sent) = tokio::join!(sleeper, canceller);
        assert!(sent);
        assert!(super::is_statement_timeout(&slept.unwrap_err()));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        drop_owner(&pool, uid).await;
    }

    #[test]
    fn search_cursor_round_trips() {
        let at = "2026-10-21T10:11:12.345678Z".parse::<DateTime<Utc>>().unwrap();
        let raw = super::search_cursor(at, "cct:with:colons");
        assert_eq!(super::parse_search_cursor(&raw), Some((at, "cct:with:colons".to_owned())));
        assert_eq!(super::parse_search_cursor("nope"), None);
        assert_eq!(super::parse_search_cursor("12:"), None);
    }

    #[test]
    fn conversation_pages_seek_the_session_id_index() {
        let migration = include_str!("../../../../migrations/137_stream_events_session_id.up.sql");
        assert!(migration.contains("ON stream_events (session_id, id)"));
        for order in [super::ConversationOrder::Desc, super::ConversationOrder::Asc] {
            let sql = super::conversation_sql(order);
            assert!(sql.contains("WHERE session_id = $1") && sql.contains("ORDER BY id "));
        }
    }

    #[test]
    fn conversation_order_defaults_to_desc() {
        let q: super::ConversationQuery =
            serde_json::from_value(serde_json::json!({"limit": 20})).unwrap();
        assert_eq!(q.order, super::ConversationOrder::Desc);
        assert!(super::conversation_sql(q.order).ends_with("ORDER BY id DESC LIMIT $3"));
    }

    #[test]
    fn conversation_order_asc_flips_the_inner_order_by() {
        let q: super::ConversationQuery =
            serde_json::from_value(serde_json::json!({"limit": 20, "order": "asc"})).unwrap();
        assert_eq!(q.order, super::ConversationOrder::Asc);
        assert!(super::conversation_sql(q.order).ends_with("ORDER BY id ASC LIMIT $3"));
        let desc = super::conversation_sql(super::ConversationOrder::Desc);
        assert_eq!(
            super::conversation_sql(super::ConversationOrder::Asc).replace("id ASC", "id DESC"),
            desc,
            "asc/desc must differ only in the ORDER BY direction"
        );
    }

    #[test]
    fn draft_row_fields_strip_env_and_blank_columns() {
        let req: super::SpawnRequest = serde_json::from_value(serde_json::json!({
            "machine_id": "m", "working_dir": "/w", "prompt": "hi", "prompt_name": null,
            "name": "  ", "model": "opus", "effort": "",
            "env": {"TOKEN": "secret"}, "env_keys": ["TOKEN"], "save_draft": true
        }))
        .unwrap();
        let f = super::DraftRowFields::from_request(&req);
        assert_eq!(f.adapter_id, "claude-code");
        assert_eq!(f.name, None);
        assert_eq!(f.model, Some("opus"));
        assert_eq!(f.effort, None);
        assert!(f.payload.env.is_empty());
        assert!(!f.payload.save_draft);
        assert_eq!(f.payload.env_keys, vec!["TOKEN"]);
        let json = serde_json::to_value(&f.payload).unwrap();
        assert!(json.get("env").is_none(), "{json}");
    }

    #[test]
    fn oversize_query_is_bad_request() {
        assert!(super::check_query_len(&"a".repeat(cctui_query::MAX_QUERY_LEN)).is_ok());
        let err = super::check_query_len(&"(".repeat(20_000)).unwrap_err();
        assert!(matches!(err, super::AppError::Status(axum::http::StatusCode::BAD_REQUEST, _)));
    }

    #[test]
    fn compile_node_is_depth_bounded() {
        let mut node = cctui_query::Node::Text { value: "x".into(), phrase: false };
        for _ in 0..100_000 {
            node = cctui_query::Node::Not { child: Box::new(node) };
        }
        let mut params = Vec::new();
        let sql = std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                let sql = compile_node(&node, &mut params);
                std::mem::forget(node);
                sql
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(sql.contains("FALSE"));
    }

    fn compile(q: &str) -> (String, Vec<String>) {
        let mut params = Vec::new();
        let sql = compile_node(&cctui_query::parse(q), &mut params);
        let texts = params
            .into_iter()
            .map(|p| match p {
                SqlParam::Text(s) => s,
                SqlParam::Bool(b) => b.to_string(),
            })
            .collect();
        (sql, texts)
    }

    #[test]
    fn field_values_empty_context_is_context_free() {
        let (sql, ctx) = field_values_sql("model", "").expect("model is dynamic");
        assert!(ctx.is_empty());
        assert!(sql.contains("WHERE (TRUE) AND"), "{sql}");
        assert!(sql.contains("$1::uuid IS NULL"), "{sql}");
        assert!(sql.contains("$2::text IS NULL"), "{sql}");
    }

    #[test]
    fn field_values_context_ands_in_and_shifts_binds() {
        let (sql, ctx) = field_values_sql("model", "account=acctbot").expect("model is dynamic");
        assert_eq!(ctx.len(), 1);
        match &ctx[0] {
            SqlParam::Text(s) => assert_eq!(s, "acctbot"),
            SqlParam::Bool(_) => panic!("expected text bind"),
        }
        assert!(sql.contains("account_providers"), "context predicate present:\n{sql}");
        assert!(sql.contains("lower(${1}") || sql.contains("lower($1"), "{sql}");
        assert!(sql.contains("$2::uuid IS NULL"), "{sql}");
        assert!(sql.contains("$3::text IS NULL"), "{sql}");
    }

    #[test]
    fn field_values_unknown_field_is_none() {
        assert!(field_values_sql("nope", "").is_none());
    }

    fn ts(secs: i64) -> chrono::DateTime<Utc> {
        chrono::DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn sort_pins_first_then_last_message_falling_back_to_registration() {
        struct Case {
            id: &'static str,
            pinned: bool,
            registered: i64,
            last_message: Option<i64>,
        }
        let cases = [
            Case { id: "old-unpinned", pinned: false, registered: 10, last_message: None },
            Case { id: "pinned-quiet", pinned: true, registered: 5, last_message: None },
            Case { id: "newest-msg", pinned: false, registered: 1, last_message: Some(100) },
            Case { id: "pinned-chatty", pinned: true, registered: 2, last_message: Some(50) },
            Case { id: "registered-late", pinned: false, registered: 60, last_message: None },
            Case { id: "stale-msg", pinned: false, registered: 70, last_message: Some(20) },
        ];
        let with_ts = cases
            .iter()
            .map(|c| {
                let mut s = bare_session(c.id);
                s.pinned = c.pinned;
                s.last_message_at = c.last_message.map(ts);
                (ts(c.registered), s)
            })
            .collect();
        let ids: Vec<String> = super::sort_sessions(with_ts).into_iter().map(|s| s.id).collect();
        assert_eq!(
            ids,
            [
                "pinned-chatty",
                "pinned-quiet",
                "newest-msg",
                "registered-late",
                "stale-msg",
                "old-unpinned"
            ]
        );
    }

    #[test]
    fn sort_of_nothing_is_nothing() {
        assert!(super::sort_sessions(Vec::new()).is_empty());
    }

    #[test]
    fn last_turn_cache_signals() {
        struct Case {
            name: &'static str,
            cache_read: i64,
            cache_creation: i64,
            prev_context: i64,
            cold: bool,
            burst: Option<u64>,
        }
        let cases = [
            Case {
                name: "read back most of the previous context",
                cache_read: 800,
                cache_creation: 50,
                prev_context: 1000,
                cold: false,
                burst: Some(850),
            },
            Case {
                name: "read back under half the previous context",
                cache_read: 400,
                cache_creation: 600,
                prev_context: 1000,
                cold: true,
                burst: Some(1000),
            },
            Case {
                name: "exactly half is not cold",
                cache_read: 500,
                cache_creation: 0,
                prev_context: 1000,
                cold: false,
                burst: Some(500),
            },
            Case {
                name: "first turn that only wrote cache",
                cache_read: 0,
                cache_creation: 300,
                prev_context: 0,
                cold: true,
                burst: Some(300),
            },
            Case {
                name: "first turn that read something",
                cache_read: 10,
                cache_creation: 300,
                prev_context: 0,
                cold: false,
                burst: Some(310),
            },
            Case {
                name: "first turn with no cache activity",
                cache_read: 0,
                cache_creation: 0,
                prev_context: 0,
                cold: false,
                burst: None,
            },
            Case {
                name: "negative counters clamp",
                cache_read: -5,
                cache_creation: -5,
                prev_context: 100,
                cold: true,
                burst: None,
            },
        ];
        for c in cases {
            let turn = super::LastTurn {
                input: 0,
                cache_read: c.cache_read,
                cache_creation: c.cache_creation,
                at: ts(0),
                prev_context: c.prev_context,
            };
            assert_eq!(turn.cache_cold(), c.cold, "{}", c.name);
            assert_eq!(turn.estimated_burst_tokens(), c.burst, "{}", c.name);
        }
    }

    fn last_turn(
        input: i64,
        cache_read: i64,
        cache_creation: i64,
        at: DateTime<Utc>,
        prev_context: i64,
    ) -> super::LastTurn {
        super::LastTurn { input, cache_read, cache_creation, at, prev_context }
    }

    #[test]
    fn fold_last_turns_pairs_newest_with_previous_context() {
        let rows = vec![
            ("a".to_string(), 100, 200, 300, ts(9), 1),
            ("a".to_string(), 10, 20, 30, ts(8), 2),
            ("b".to_string(), 1, 2, 3, ts(7), 1),
            ("orphan".to_string(), 5, 5, 5, ts(6), 2),
            ("neg".to_string(), 0, 0, 0, ts(5), 1),
            ("neg".to_string(), -1, -2, 7, ts(4), 2),
        ];
        let folded = super::fold_last_turns(rows);
        assert_eq!(
            folded["a"],
            super::LastTurn {
                input: 100,
                cache_read: 200,
                cache_creation: 300,
                at: ts(9),
                prev_context: 60,
            }
        );
        assert_eq!(
            folded["b"],
            super::LastTurn {
                input: 1,
                cache_read: 2,
                cache_creation: 3,
                at: ts(7),
                prev_context: 0,
            }
        );
        assert!(!folded.contains_key("orphan"));
        assert_eq!(folded["neg"].prev_context, 7);
    }

    #[test]
    fn enrich_with_an_empty_context_leaves_items_untouched() {
        let mut item = bare_session("s");
        item.machine_name = Some("kept".into());
        let before = serde_json::to_value(&item).unwrap();
        let out = super::enrich(vec![(ts(0), item)], super::EnrichContext::default());
        assert_eq!(out.len(), 1);
        assert_eq!(serde_json::to_value(&out[0].1).unwrap(), before);
    }

    #[test]
    fn enrich_merges_every_signal_by_session_id() {
        let mut item = bare_session("s");
        item.machine_id = "host-a".into();
        item.last_heartbeat = Some(ts(0));
        let mut other = bare_session("other");
        other.machine_id = "unknown".into();

        let mut ctx = super::EnrichContext { archive_after_secs: 60, ..Default::default() };
        ctx.machines.insert("host-a".into(), ("Alpha".into(), Some(7), "vm".into()));
        ctx.token_usage.insert(
            "s".into(),
            cctui_proto::models::TokenUsage { tokens_in: 11, tokens_out: 3, ..Default::default() },
        );
        ctx.last_messages.insert("s".into(), (Some("hello".into()), ts(5)));
        ctx.unread = Some(std::iter::once(("s".to_string(), 4)).collect());
        ctx.todos
            .insert("s".into(), serde_json::json!([{"content": "do it", "status": "pending"}]));
        ctx.signals.insert(
            "s".into(),
            super::SignalRow {
                id: "s".into(),
                tempo: Some("hibernated".into()),
                activity: Some("editing".into()),
                session_name: Some("named".into()),
                model: Some("m".into()),
                effort: Some("high".into()),
                soft_limit_reason: None,
                last_tool_name: Some("Bash".into()),
                tool_use_count: -3,
                children: serde_json::json!([
                    {"id": "1", "href": "https://x/pr/1", "kind": "pr"},
                    {"id": "2", "href": "https://x/issue/2", "kind": "issue"}
                ]),
                end_reason: Some("completed".into()),
                end_detail: Some("done".into()),
                ended_at: Some(ts(9)),
                permission_mode: Some("yolo".into()),
                archived_by: Some("user".into()),
                archived_at: Some(ts(10)),
                keepalive_json: Some(serde_json::json!({"interval_secs": 5, "max_ticks": 2})),
                last_keepalive_at: Some(ts(8)),
                ..Default::default()
            },
        );
        ctx.labels.insert(
            "s".into(),
            vec![super::Label { id: "l1".into(), name: "bug".into(), color: "#f00".into() }],
        );
        ctx.account_names.insert("s".into(), "acct".into());
        ctx.with_credentials.insert("s".into());
        ctx.traffic_observed.insert("s".into());
        ctx.auto_approve.insert("s".into());
        ctx.last_turns.insert("s".into(), last_turn(50, 100, 900, ts(7), 1000));

        let out = super::enrich(vec![(ts(0), item), (ts(1), other)], ctx);
        let s = &out[0].1;
        assert_eq!(s.machine_name.as_deref(), Some("Alpha"));
        assert_eq!(s.machine_hue, Some(7));
        assert_eq!(s.machine_kind.as_deref(), Some("vm"));
        assert_eq!((s.token_usage.tokens_in, s.token_usage.tokens_out), (11, 3));
        assert_eq!(s.last_message_text.as_deref(), Some("hello"));
        assert_eq!(s.last_message_at, Some(ts(5)));
        assert_eq!(s.unread_count, 4);
        assert_eq!(s.todos.len(), 1);
        assert_eq!(s.todos[0].content, "do it");
        assert!(s.hibernated);
        assert_eq!(s.name.as_deref(), Some("named"));
        assert_eq!(s.model.as_deref(), Some("m"));
        assert_eq!(s.effort.as_deref(), Some("high"));
        assert_eq!(s.permission_mode.as_deref(), Some("yolo"));
        assert!(!s.pinned);
        assert_eq!(s.activity_detail.as_deref(), Some("editing"));
        assert_eq!(s.last_tool_name.as_deref(), Some("Bash"));
        assert_eq!(s.tool_use_count, 0);
        assert_eq!(s.pr_links, ["https://x/pr/1"]);
        assert_eq!(s.end_reason, Some(cctui_proto::models::SessionEndReason::Completed));
        assert_eq!(s.end_detail.as_deref(), Some("done"));
        assert_eq!(s.ended_at, Some(ts(9)));
        assert_eq!(s.archived_by, Some(RemoveInitiator::User));
        assert_eq!(s.archived_at, Some(ts(10)));
        assert_eq!(s.auto_archive_at, Some(ts(60)));
        assert_eq!(s.keepalive.as_ref().map(|k| k.max_ticks), Some(2));
        assert_eq!(s.last_keepalive_at, Some(ts(8)));
        assert_eq!(s.labels.len(), 1);
        assert_eq!(s.labels[0].name, "bug");
        assert_eq!(s.account_name.as_deref(), Some("acct"));
        assert!(s.has_token_credentials);
        assert!(s.account_traffic_observed);
        assert!(s.auto_approve);
        assert_eq!(s.last_activity_at, Some(ts(7)));
        assert!(s.cache_cold);
        assert_eq!(s.estimated_burst_tokens, Some(1000));
        assert_eq!(s.context_tokens, Some(1050));

        let o = &out[1].1;
        assert_eq!(o.machine_name, None);
        assert_eq!(o.unread_count, 0);
        assert!(!o.has_token_credentials && !o.account_traffic_observed && !o.auto_approve);
        assert_eq!(o.account_name, None);
        assert!(o.labels.is_empty());
    }

    #[test]
    fn enrich_keeps_a_machine_name_the_row_already_resolved() {
        let mut item = bare_session("s");
        item.machine_id = "host-a".into();
        item.machine_name = Some("from-join".into());
        let mut ctx = super::EnrichContext::default();
        ctx.machines.insert("host-a".into(), ("Alpha".into(), Some(7), "vm".into()));
        let out = super::enrich(vec![(ts(0), item)], ctx);
        assert_eq!(out[0].1.machine_name.as_deref(), Some("from-join"));
        assert_eq!(out[0].1.machine_hue, None);
    }

    #[test]
    fn enrich_without_a_viewer_leaves_unread_at_zero() {
        let item = bare_session("s");
        let ctx = super::EnrichContext { unread: None, ..Default::default() };
        let out = super::enrich(vec![(ts(0), item)], ctx);
        assert_eq!(out[0].1.unread_count, 0);
    }

    #[test]
    fn fold_token_totals_sums_models_and_reads_null_as_zero() {
        let rows = vec![
            ("s".to_string(), Some("m1".to_string()), Some(10), Some(2), Some(5), Some(1)),
            ("s".to_string(), None, Some(1), None, None, Some(-4)),
            ("t".to_string(), Some("m1".to_string()), None, None, None, None),
        ];
        let folded = super::fold_token_totals(rows, &std::collections::HashMap::new());
        let s = &folded["s"];
        assert_eq!(
            (s.tokens_in, s.tokens_out, s.cache_read_tokens, s.cache_creation_tokens),
            (11, 2, 5, 1)
        );
        assert!(s.cost_usd.abs() < f64::EPSILON);
        let t = &folded["t"];
        assert_eq!((t.tokens_in, t.tokens_out), (0, 0));
    }

    #[test]
    fn a_session_list_prices_cache_writes_like_the_gateway_does() {
        let rows = vec![(
            "s".to_string(),
            Some("m1".to_string()),
            Some(1_000_000),
            Some(0),
            Some(0),
            Some(1_000_000),
        )];
        let catalog = serde_json::json!([{ "model": "m1", "price_input_per_mtok": 3.0 }]);
        let catalogs = std::iter::once(("s".to_string(), catalog)).collect();
        let cost = super::fold_token_totals(rows, &catalogs)["s"].cost_usd;
        assert!((cost - 6.0).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn cap_unread_clamps_to_badge_ceiling() {
        assert_eq!(cap_unread(0), 0);
        assert_eq!(cap_unread(5), 5);
        assert_eq!(cap_unread(99), 99);
        assert_eq!(cap_unread(100), 99);
        assert_eq!(cap_unread(1_000_000), 99);
        assert_eq!(cap_unread(-1), 0);
    }

    #[test]
    fn compile_plain_keyword_matches_from_a_word_start() {
        let (sql, params) = compile("hello");
        assert!(sql.contains("((s.id ILIKE $1 AND s.id ~* $2) OR"), "{sql}");
        assert!(sql.contains("(s.working_dir ILIKE $1 AND s.working_dir ~* $2)"), "{sql}");
        assert!(sql.contains("c.body ILIKE $1 AND c.body ~* $2"), "{sql}");
        assert_eq!(params, ["%hello%", "\\mhello"]);
    }

    #[test]
    fn quoted_and_star_terms_match_anywhere() {
        for q in ["\"hook\"", "*hook", "*hook*"] {
            let (sql, params) = compile(q);
            assert!(!sql.contains("~*"), "{q}: {sql}");
            assert_eq!(params, ["%hook%"], "{q}");
        }
        let (_, params) = compile("hook*");
        assert_eq!(params, ["%hook%", "\\mhook"], "a trailing star is the default prefix match");
        let (_, params) = compile("*");
        assert_eq!(params, ["%*%"], "a lone star stays literal");
    }

    #[test]
    fn word_start_regex_escapes_punctuation_and_skips_non_word_starts() {
        assert_eq!(super::word_start_regex("a.b(c)").as_deref(), Some("\\ma\\.b\\(c\\)"));
        assert_eq!(super::word_start_regex("caf\u{e9}").as_deref(), Some("\\mcaf\u{e9}"));
        assert_eq!(super::word_start_regex(".env"), None);
        assert_eq!(super::word_start_regex("--flag"), None);
        assert_eq!(super::word_start_regex(""), None);
    }

    #[test]
    fn a_phrase_between_smart_quotes_parses_as_one_phrase() {
        let q = super::straighten_phrase_quotes("\u{201C}master...HEAD (three dots).\u{201D} gate");
        assert_eq!(
            cctui_query::parse(&q).free_text_terms(),
            vec!["master...HEAD (three dots).".to_string(), "gate".to_string()]
        );
        let low = super::straighten_phrase_quotes("\u{201E}so\u{201C}");
        assert_eq!(cctui_query::parse(&low).free_text_terms(), vec!["so".to_string()]);
        let kept = "\"It\u{2019}s \u{201C}quoted\u{201D} text\"";
        assert_eq!(super::straighten_phrase_quotes(kept), kept, "straight quotes win");
        assert_eq!(super::straighten_phrase_quotes("plain words"), "plain words");
    }

    #[test]
    fn free_text_patterns_are_folded_like_the_chunks() {
        let (_, params) = compile("\"it\u{2019}s  \u{201C}done\u{201D}\"");
        assert_eq!(params, vec!["%it's \"done\"%".to_string()]);
    }

    #[test]
    fn compile_multi_keywords_and() {
        let (sql, params) = compile("foo bar");
        assert!(sql.contains(") AND ("), "{sql}");
        assert_eq!(params, ["%foo%", "\\mfoo", "%bar%", "\\mbar"]);
        assert!(sql.contains("c.body ILIKE $3 AND c.body ~* $4"), "{sql}");
    }

    #[test]
    fn compile_or_between_keywords() {
        let (sql, _) = compile("foo OR bar");
        // Terms joined by OR at the top level; the only AND is the one inside
        // the free-text EXISTS subquery, never a top-level `) AND (` join.
        assert!(sql.contains(") OR ("), "top-level OR join:\n{sql}");
        assert!(!sql.contains(") AND ("), "no top-level AND join:\n{sql}");
    }

    #[test]
    fn compile_machine_filter() {
        let (sql, params) = compile("machine:dev1");
        assert!(sql.contains("COALESCE(m.display_name, m.name)) = lower($1)"));
        assert!(sql.contains("lower(s.machine_id) = lower($1)"));
        assert_eq!(params, vec!["dev1".to_string()]);
    }

    #[test]
    fn compile_tag_filter_uses_label_join() {
        let (sql, params) = compile("tag:infra");
        assert!(sql.contains("session_labels"));
        assert!(sql.contains("lower(l.name) = lower($1)"));
        assert_eq!(params, vec!["infra".to_string()]);
    }

    #[test]
    fn compile_account_filter_uses_token_join() {
        let (sql, _) = compile("account:personal");
        assert!(sql.contains("session_tokens"));
        assert!(sql.contains("lower(a.name) = lower($1)"));
    }

    #[test]
    fn compile_title_contains() {
        let (sql, params) = compile("title:fix");
        assert!(sql.contains("s.session_name, '') ILIKE $1"));
        assert_eq!(params, vec!["%fix%".to_string()]);
    }

    #[test]
    fn compile_model_filter_falls_back_to_metadata() {
        let (sql, params) = compile("model:claude-opus-4-7[1m]");
        assert!(sql.contains("COALESCE(s.model, s.metadata->>'model', '') ILIKE $1"));
        assert_eq!(params, vec!["%claude-opus-4-7[1m]%".to_string()]);
    }

    #[test]
    fn compile_negation() {
        let (sql, _) = compile("-machine:dev1");
        assert!(sql.starts_with("(NOT "));
    }

    #[test]
    fn compile_group_or_and_keyword() {
        let (sql, params) = compile("( machine:m2pro OR machine:dev1 ) AND keyword");
        assert!(sql.contains(" OR "));
        assert!(sql.contains(" AND "));
        assert_eq!(params.len(), 4);
        assert_eq!(params[2], "%keyword%");
    }

    #[test]
    fn compile_pinned_binds_bool() {
        let mut params = Vec::new();
        let sql = compile_node(&cctui_query::parse("pinned:true"), &mut params);
        assert!(sql.contains("s.pinned = $1"));
        assert!(matches!(params.as_slice(), [SqlParam::Bool(true)]));
    }

    #[test]
    fn compile_status_in_list() {
        let (sql, params) = compile("status:active,inactive");
        assert!(sql.contains("lower(s.status) = lower($1)"));
        assert!(sql.contains("lower(s.status) = lower($2)"));
        assert!(sql.contains(" OR "));
        assert_eq!(params, vec!["active".to_string(), "inactive".to_string()]);
    }

    #[test]
    fn compile_malformed_degrades_to_text_not_error() {
        let (sql, params) = compile("( machine:dev1 AND");
        assert!(sql.contains("lower(s.machine_id) = lower($1)"));
        assert_eq!(params, vec!["dev1".to_string()]);
        let (sql, _) = compile("unknown:field:mess ((");
        assert!(sql.contains("ILIKE $1"));
    }

    #[test]
    fn compile_empty_is_true() {
        let (sql, params) = compile("");
        assert_eq!(sql, "TRUE");
        assert!(params.is_empty());
    }

    #[test]
    fn compile_dir_and_effort() {
        let (sql, params) = compile("dir:cctui effort:high");
        assert!(sql.contains("s.working_dir ILIKE $1"));
        assert!(sql.contains("lower(COALESCE(s.effort, '')) = lower($2)"));
        assert_eq!(params, vec!["%cctui%".to_string(), "high".to_string()]);
    }

    fn attention_from_signals(
        tempo: Option<&str>,
        agent_state: Option<&str>,
        activity: Option<&str>,
    ) -> Option<Attention> {
        attention_from_bucket(bucket_from_signals(
            tempo,
            agent_state,
            activity,
            None,
            &[],
            &std::collections::HashMap::new(),
        ))
    }

    #[test]
    fn liveness_active_within_active_window() {
        let hb = Utc::now() - Duration::seconds(60);
        assert_eq!(derive_liveness(hb), Liveness::Active);
    }

    #[test]
    fn liveness_stale_between_windows() {
        let hb = Utc::now() - Duration::minutes(20);
        assert_eq!(derive_liveness(hb), Liveness::Stale);
    }

    #[test]
    fn liveness_dead_past_dead_window() {
        let hb = Utc::now() - Duration::hours(3);
        assert_eq!(derive_liveness(hb), Liveness::Dead);
    }

    #[test]
    fn attention_needs_input_when_tempo_blocked() {
        assert_eq!(
            attention_from_signals(Some("blocked"), Some("working"), None),
            Some(Attention::NeedsInput),
        );
    }

    #[test]
    fn no_attention_when_tempo_active() {
        assert_eq!(attention_from_signals(Some("active"), Some("working"), None), None);
    }

    #[test]
    fn no_attention_when_blocked_but_already_failed() {
        // activity=failure short-circuits to Done before the blocked check.
        assert_eq!(attention_from_signals(Some("blocked"), None, Some("failure")), None);
    }

    #[test]
    fn no_attention_when_no_signals() {
        assert_eq!(attention_from_signals(None, None, None), None);
    }

    fn bucket4(
        tempo: Option<&str>,
        agent_state: Option<&str>,
        activity: Option<&str>,
        soft_limit: Option<&str>,
    ) -> Bucket {
        bucket_from_signals(
            tempo,
            agent_state,
            activity,
            soft_limit,
            &[],
            &std::collections::HashMap::new(),
        )
    }

    #[test]
    fn bucket_reflects_signals() {
        use cctui_proto::classifier::Bucket;
        assert_eq!(bucket4(Some("blocked"), Some("working"), None, None), Bucket::Blocked);
        assert_eq!(bucket4(Some("active"), None, None, None), Bucket::Working);
        assert_eq!(bucket4(None, Some("stopped"), None, None), Bucket::Done);
        assert_eq!(bucket4(None, None, Some("success"), None), Bucket::Done);
        // a durable soft-limit block forces Blocked even over an
        // otherwise-Done/active session.
        assert_eq!(
            bucket4(Some("active"), None, Some("success"), Some("rate-limited")),
            Bucket::Blocked
        );
    }

    fn listed(status: &str, tempo: &str, state: &str, heartbeat_age_secs: i64) -> Bucket {
        let mut item = bare_session("s");
        item.last_heartbeat = Some(Utc::now() - chrono::Duration::seconds(heartbeat_age_secs));
        let mut ctx = super::EnrichContext::default();
        ctx.signals.insert(
            "s".into(),
            super::SignalRow {
                id: "s".into(),
                status: status.into(),
                tempo: Some(tempo.into()),
                agent_state: Some(state.into()),
                children: serde_json::json!([]),
                ..Default::default()
            },
        );
        super::enrich(vec![(ts(0), item)], ctx)[0].1.bucket
    }

    #[test]
    fn an_ended_row_is_listed_as_done_whatever_tempo_it_kept() {
        assert_eq!(listed("ended", "active", "running", 5), Bucket::Done);
        assert_eq!(listed("failed", "active", "adopted", 5), Bucket::Done);
        assert_eq!(listed("active", "active", "running", 5), Bucket::Working);
    }

    #[test]
    fn a_session_with_something_still_to_come_announces_no_archive() {
        let archive_at = |still_to_come: bool| {
            let mut item = bare_session("s");
            item.last_heartbeat = Some(ts(0));
            let mut ctx = super::EnrichContext { archive_after_secs: 60, ..Default::default() };
            let row = super::SignalRow {
                id: "s".into(),
                children: serde_json::json!([]),
                still_to_come,
                ..Default::default()
            };
            ctx.signals.insert("s".into(), row);
            super::enrich(vec![(ts(0), item)], ctx)[0].1.auto_archive_at
        };
        assert_eq!(archive_at(false), Some(ts(60)));
        assert_eq!(archive_at(true), None);
    }

    #[test]
    fn a_working_row_without_a_recent_heartbeat_stays_working() {
        let stale = 24 * 60 * 60;
        assert_eq!(listed("active", "active", "adopted", stale), Bucket::Working);
        assert_eq!(listed("inactive", "active", "working", stale), Bucket::Working);
        assert_eq!(listed("active", "idle", "done", stale), Bucket::Done);
        assert_eq!(listed("ended", "active", "working", stale), Bucket::Done);
    }

    #[test]
    fn an_idle_session_with_an_open_failing_pr_is_blocked() {
        use cctui_proto::classifier::{OwnedPrStatus, PrStatusCache};
        let children = [SessionChild {
            id: "1".into(),
            href: "https://github.com/o/r/pull/1".into(),
            kind: "pr".into(),
        }];
        let cache = PrStatusCache::new();
        cache.upsert(
            "https://github.com/o/r/pull/1",
            OwnedPrStatus {
                state: "OPEN".into(),
                checks_passed: 3,
                checks_failed: 1,
                checks_pending: 0,
                review: "REVIEW_REQUIRED".into(),
            },
        );
        let snap = cache.snapshot();
        let map = PrStatusCache::borrow_map(&snap);
        assert_eq!(
            bucket_from_signals(None, Some("idle"), None, None, &children, &map),
            Bucket::Blocked
        );
        cache.remove("https://github.com/o/r/pull/1");
        let snap2 = cache.snapshot();
        let map2 = PrStatusCache::borrow_map(&snap2);
        assert_eq!(
            bucket_from_signals(None, Some("idle"), None, None, &children, &map2),
            Bucket::Done
        );
    }

    #[test]
    fn collapses_newlines_and_runs_of_whitespace() {
        let raw = "line one\n\nline two\t\t  line three";
        assert_eq!(normalize_last_message(raw), "line one line two line three");
    }

    #[test]
    fn truncates_with_ellipsis_past_max() {
        let raw = "a".repeat(250);
        let out = normalize_last_message(&raw);
        // 200 chars + the ellipsis.
        assert_eq!(out.chars().count(), 201);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn does_not_ellipsis_short_text() {
        let raw = "short message";
        assert_eq!(normalize_last_message(raw), "short message");
    }

    #[test]
    fn handles_cjk_and_emoji_by_char_count_not_bytes() {
        // 200 of these = 200 chars, well under the cap.
        let raw = "漢".repeat(200);
        let out = normalize_last_message(&raw);
        assert_eq!(out.chars().count(), 200);
        assert!(!out.ends_with('…'));
    }

    #[test]
    fn truncates_cjk_at_char_boundary_not_byte() {
        // 250 CJK chars (3 bytes each in UTF-8 = 750 bytes).
        let raw = "漢".repeat(250);
        let out = normalize_last_message(&raw);
        assert_eq!(out.chars().count(), 201);
        assert!(out.ends_with('…'));
    }

    /// Reference `make_snippet` oracle: the optimised version must produce
    /// byte-identical snippets.
    fn make_snippet_reference(text: &str, needles: &[String]) -> String {
        const WINDOW: usize = 200;
        let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let hay = collapsed.to_lowercase();
        let chars: Vec<char> = collapsed.chars().collect();
        let match_byte =
            needles.iter().filter_map(|n| hay.find(&n.to_lowercase())).min().unwrap_or(0);
        let match_char = collapsed[..match_byte].chars().count();
        let start = match_char.saturating_sub(WINDOW / 2);
        let end = (start + WINDOW).min(chars.len());
        let mut out = String::new();
        if start > 0 {
            out.push('\u{2026}');
        }
        out.extend(&chars[start..end]);
        if end < chars.len() {
            out.push('\u{2026}');
        }
        out
    }

    #[test]
    fn snippet_output_is_byte_identical_to_the_reference() {
        let long = "lorem ipsum dolor sit amet ".repeat(60);
        let unicode =
            "\u{3053}\u{3093}\u{306b}\u{3061}\u{306f} caf\u{e9} na\u{ef}ve \u{1f980} crab "
                .repeat(40);
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("", vec!["x".into()]),
            ("short text", vec![]),
            ("short text", vec!["nomatch".into()]),
            ("the quick brown fox", vec!["brown".into()]),
            ("The Quick BROWN Fox", vec!["brown".into()]),
            ("  collapse   all \n\t whitespace  runs ", vec!["all".into()]),
            (long.as_str(), vec!["dolor".into()]),
            (long.as_str(), vec!["nomatch".into()]),
            (unicode.as_str(), vec!["crab".into()]),
            (unicode.as_str(), vec!["caf\u{e9}".into()]),
            (unicode.as_str(), vec!["\u{1f980}".into()]),
            // Multi-needle: the window centres on the earliest hit, not the first listed.
            (long.as_str(), vec!["amet".into(), "lorem".into()]),
            ("exactly at the boundary", vec!["boundary".into()]),
        ];
        for (text, needles) in cases {
            assert_eq!(
                make_snippet(text, &needles),
                make_snippet_reference(text, &needles),
                "snippet drifted for {text:?} / {needles:?}"
            );
        }
    }

    #[test]
    fn a_word_start_needle_centres_past_an_infix_hit() {
        use super::Anchor::{Anywhere, Word};
        let text = format!("lefthook {} the hooks", "x ".repeat(300));
        let word = super::anchored_snippet(&text, &[("hook".to_owned(), Word)]);
        assert!(word.contains("the hooks") && !word.contains("lefthook"), "{word}");
        let infix = super::anchored_snippet(&text, &[("hook".to_owned(), Anywhere)]);
        assert!(infix.starts_with("lefthook"), "{infix}");
        assert_eq!(infix, make_snippet(&text, &["hook".to_owned()]));
    }

    #[test]
    fn find_term_follows_the_word_start_rule() {
        use super::Anchor::{Anywhere, Word};
        assert_eq!(super::find_term("lefthook hook", "hook", Word), Some(9));
        assert_eq!(super::find_term("usehook_hook", "hook", Word), None, "_ is a word char");
        assert_eq!(super::find_term("(hook", "hook", Word), Some(1));
        assert_eq!(super::find_term("caf\u{e9}hook", "hook", Word), None);
        assert_eq!(super::find_term("lefthook", "hook", Anywhere), Some(4));
        assert_eq!(super::find_term("a.env", ".env", Word), Some(1), "no word start to anchor");
    }

    #[test]
    fn session_search_needles_keep_each_term_anchor() {
        let terms = super::Terms::of_query(&cctui_query::parse("\u{FB01}x \"a b\" *c"));
        assert_eq!(
            terms.anchored_needles(),
            [
                ("fix".to_owned(), super::Anchor::Word),
                ("a b".to_owned(), super::Anchor::Anywhere),
                ("c".to_owned(), super::Anchor::Anywhere),
                ("\u{FB01}x".to_owned(), super::Anchor::Word),
            ]
        );
        assert_eq!(terms.needles(), ["fix", "a b", "c", "\u{FB01}x"]);
    }

    #[test]
    fn snippet_never_exceeds_the_window() {
        let long = "abcdefghij ".repeat(200);
        let out = make_snippet(&long, &["abcdefghij".to_string()]);
        // 200 chars plus at most one ellipsis on each side.
        assert!(out.chars().count() <= 202, "{}", out.chars().count());
    }

    #[test]
    fn snippet_sql_returns_one_row_per_session() {
        let sql = snippet_sql(1);
        assert!(sql.contains("CROSS JOIN LATERAL"), "{sql}");
        assert!(sql.contains("ORDER BY c.event_id DESC LIMIT 50"), "ranks a bounded set: {sql}");
        assert!(sql.contains("plainto_tsquery('simple', $3)"), "{sql}");
        assert!(sql.contains("unnest($1::text[])"), "{sql}");
        // A per-session LATERAL replaces the whole-table DISTINCT ON: bringing
        // that back re-scans every matching event of every session.
        assert!(!sql.contains("DISTINCT ON"), "{sql}");
    }

    #[test]
    fn snippet_sql_binds_every_pattern_then_the_rank_terms() {
        let sql = snippet_sql(3);
        for i in 2..=4 {
            assert!(sql.contains(&format!("c.body ILIKE ${i}")), "{sql}");
        }
        assert!(sql.contains("plainto_tsquery('simple', $5)"), "{sql}");
        for i in 6..=8 {
            assert!(sql.contains(&format!("c.body ~* ${i}")), "{sql}");
        }
        assert!(!sql.contains("$9"), "{sql}");
    }

    #[test]
    fn snippet_sql_ranks_by_distinct_terms_before_ts_rank() {
        let sql = snippet_sql(2);
        let order = sql.find("ORDER BY ((m.body ILIKE $2 AND m.body ~* $5)::int").expect(&sql);
        assert!(sql[order..].contains("+ (m.body ILIKE $3 AND m.body ~* $6)::int) DESC"), "{sql}");
        assert!(order < sql.find("ts_rank(").unwrap(), "{sql}");
        assert!(
            sql.contains(
                "(c.body ILIKE $2 AND c.body ~* $5) AND (c.body ILIKE $3 AND c.body ~* $6)"
            ),
            "a chunk holding every term is always a candidate: {sql}"
        );
        assert!(!snippet_sql(1).contains("LIMIT 1) UNION"), "one term needs no extra branch");
    }

    #[test]
    fn free_text_exists_keeps_the_correlation_barrier() {
        let (sql, _) = compile("hello");
        // `(SELECT s.id)` is what stops the planner hoisting the sublink into a
        // hashed subplan that rechecks every matching chunk in the table.
        assert!(sql.contains("c.session_id = (SELECT s.id)"), "{sql}");
    }

    #[test]
    fn per_session_probe_tests_text_outside_the_chunk_index() {
        let (sql, _) = compile("\"pull request\" migration");
        let fenced = sql.matches("WHERE c.session_id = (SELECT s.id) OFFSET 0) c").count();
        assert_eq!(fenced, 2, "{sql}");
        assert!(sql.contains("OFFSET 0) c WHERE c.body ILIKE $1)"), "{sql}");
        assert!(sql.contains("OFFSET 0) c WHERE c.body ILIKE $2 AND c.body ~* $3)"), "{sql}");
        assert!(!sql.contains("(SELECT s.id) AND c.body"), "text test reaches the index: {sql}");
    }

    #[test]
    fn a_junction_needs_both_end_words_whole_or_three_characters_long() {
        for term in ["context pack", "pull request now", "out of it", "Été pré"] {
            assert!(super::spans_sure_junction(term), "{term}");
        }
        for term in ["context", "xt pack", "pull re", "ab cd", "", "a b"] {
            assert!(!super::spans_sure_junction(term), "{term}");
        }
    }

    #[test]
    fn only_phrases_reach_the_chunks_through_their_junctions() {
        let page = super::SearchPage {
            limit: 10,
            offset: 0,
            cursor: None,
            uid: None,
            exclude_dispatched: false,
            started_by: super::StartedBy::All,
        };
        let root = cctui_query::parse("\"context pack\" migration");
        let (sql, params) = super::index_statement(&root, false, &page);
        assert_eq!(params.len(), 4, "{sql}");
        assert!(
            sql.contains(
                "hit_1 AS MATERIALIZED (SELECT DISTINCT c.session_id FROM (SELECT session_id, body \
                 FROM search_chunks WHERE search_junctions(body) @> search_phrase_junctions($2) \
                 OFFSET 0) c WHERE c.body ILIKE $1)"
            ),
            "{sql}"
        );
        assert!(
            sql.contains(
                "hit_2 AS MATERIALIZED (SELECT DISTINCT c.session_id FROM search_chunks c \
                 WHERE c.body ILIKE $3 AND c.body ~* $4)"
            ),
            "{sql}"
        );
        assert!(matches!(&params[1], super::SqlParam::Text(t) if t == "context pack"));

        let trigrams = super::IndexQuery::compile(&root, false);
        assert_eq!(trigrams.params.len(), 3);
        let sql = trigrams.sql(false, &page);
        assert!(!sql.contains("junctions"), "{sql}");
        assert!(
            sql.contains(
                "hit_1 AS MATERIALIZED (SELECT DISTINCT c.session_id FROM search_chunks c \
                          WHERE c.body ILIKE $1)"
            ),
            "{sql}"
        );
    }

    /// The persisted posture reaches the sessions payload and the
    /// wire shape only carries the key when it is known.
    #[test]
    fn permission_mode_rides_the_session_payload() {
        let mut item = bare_session("perm-1");
        assert!(item.permission_mode.is_none());
        let bare = serde_json::to_value(&item).unwrap();
        assert!(bare.get("permission_mode").is_none(), "an unknown posture must not be serialized");

        item.permission_mode = Some("yolo".into());
        let wire = serde_json::to_value(&item).unwrap();
        assert_eq!(wire["permission_mode"], serde_json::json!("yolo"));

        let back: cctui_proto::api::SessionListItem = serde_json::from_value(wire).unwrap();
        assert_eq!(back.permission_mode.as_deref(), Some("yolo"));
    }

    /// The get-one fallback selects the column, so an archived session still
    /// reports the posture it ran under.
    #[tokio::test]
    async fn get_session_selects_the_persisted_permission_mode() {
        let Some((pool, sid)) = seeded_session("get_session_permission_mode").await else {
            return;
        };
        sqlx::query("UPDATE sessions SET permission_mode = 'plan' WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("set posture");

        let row: Option<EndRow> = sqlx::query_as(END_ROW_SQL)
            .bind(&sid)
            .fetch_optional(&pool)
            .await
            .expect("read session");
        assert_eq!(row.expect("session row").4.as_deref(), Some("plan"));

        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("cleanup");
    }

    /// Opening a session that is no longer live reads it through
    /// `fetch_by_id`; its SELECT once lacked `room_id`, so every archived open
    /// failed with `no column found for name: room_id`.
    #[tokio::test]
    async fn an_archived_session_opens_from_the_db_with_its_room() {
        let Some((pool, sid)) = seeded_session("archived_session_opens_with_room").await else {
            return;
        };
        let room: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO rooms (user_id, name) \
             SELECT user_id, 'wave 23' FROM sessions WHERE id = $1 RETURNING id",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .expect("seed room");
        sqlx::query("UPDATE sessions SET room_id = $1, status = 'archived' WHERE id = $2")
            .bind(room)
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("archive into room");

        let row = crate::store::sessions::fetch_by_id(&pool, &sid)
            .await
            .expect("fetch_by_id must decode a full DbSession")
            .expect("session row");
        assert_eq!(row.status, "archived");
        assert_eq!(row.room_id, Some(room));
        assert_eq!(row.room_name.as_deref(), Some("wave 23"));

        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("cleanup");
    }

    #[test]
    fn the_remove_command_carries_who_asked() {
        let id = uuid::Uuid::new_v4();
        for initiator in [RemoveInitiator::User, RemoveInitiator::Automatic] {
            let cctui_proto::adapter::AdapterCommand::Remove {
                local_id,
                command_id,
                initiator: got,
            } = remove_command("sess-1", id, initiator)
            else {
                panic!("remove_command must build a Remove")
            };
            assert_eq!(local_id, "sess-1");
            assert_eq!(command_id, Some(id));
            assert_eq!(got, initiator);
        }
    }

    #[test]
    fn only_a_sweep_records_its_live_children() {
        let swept = archived_detail(3, RemoveInitiator::Automatic, Some(0));
        assert_eq!(swept["children"], 3);
        assert_eq!(swept["initiator"], "automatic");
        assert_eq!(swept["children_live"], 0);
        let user = archived_detail(3, RemoveInitiator::User, None);
        assert_eq!(user["initiator"], "user");
        assert!(user.get("children_live").is_none());
    }

    #[test]
    fn missing_parent_ids_lists_each_absent_nesting_parent_once() {
        let mut parent = bare_session("p");
        let mut a = bare_session("a");
        a.parent_id = Some("live-orch".into());
        let mut b = bare_session("b");
        b.parent_id = Some("live-orch".into());
        let mut nested = bare_session("n");
        nested.parent_id = Some("p".into());
        let mut fork = bare_session("f");
        fork.parent_id = Some("elsewhere".into());
        fork.metadata = serde_json::json!({"relation": "fork"});
        parent.parent_id = Some("other-page".into());
        let page = [a, parent, b, nested, fork, bare_session("root")];
        assert_eq!(
            super::missing_parent_ids(&page),
            vec!["live-orch".to_owned(), "other-page".to_owned()]
        );
    }

    #[tokio::test]
    async fn parent_stubs_carry_status_and_stay_owner_scoped() {
        let Some((pool, sid)) = seeded_session("parent_stubs_owner_scoped").await else {
            return;
        };
        let owner: uuid::Uuid = sqlx::query_scalar(
            "SELECT m.user_id FROM sessions s JOIN machines m ON m.id = s.machine_uuid \
             WHERE s.id = $1",
        )
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .expect("owner");
        sqlx::query("UPDATE sessions SET session_name = 'orch-x' WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("name parent");
        let ids = [sid.clone(), "no-such-session".to_owned()];

        let live = super::fetch_parent_stubs(&pool, &ids, Some(owner)).await.expect("stubs");
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].id, sid);
        assert_eq!(live[0].name.as_deref(), Some("orch-x"));
        assert_eq!(live[0].working_dir, "/w");
        assert_ne!(live[0].status, cctui_proto::models::SessionStatus::Archived);

        let stranger = uuid::Uuid::new_v4();
        assert!(super::fetch_parent_stubs(&pool, &ids, Some(stranger)).await.unwrap().is_empty());
        assert!(super::fetch_parent_stubs(&pool, &[], None).await.unwrap().is_empty());

        sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("archive parent");
        let archived = super::fetch_parent_stubs(&pool, &ids, None).await.expect("admin stubs");
        assert_eq!(archived[0].status, cctui_proto::models::SessionStatus::Archived);

        sqlx::query("DELETE FROM sessions WHERE id = $1")
            .bind(&sid)
            .execute(&pool)
            .await
            .expect("cleanup");
    }

    #[tokio::test]
    async fn a_switch_whose_audit_event_fails_is_rolled_back() {
        use crate::events::{Actor, Event, kind};

        let Some(url) = cctui_server_kernel::test_support::db_url(
            "a_switch_whose_audit_event_fails_is_rolled_back",
        ) else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let uid = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("u-{uid}"))
            .bind(format!("k-{uid}"))
            .execute(&pool)
            .await
            .unwrap();
        let sid = format!("switch-{uid}");
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, user_id, working_dir, status) \
             VALUES ($1, 'm', $2, '/w', 'active')",
        )
        .bind(&sid)
        .bind(uid)
        .execute(&pool)
        .await
        .unwrap();
        let from = account_on(&pool, uid, &format!("from-{uid}")).await;
        let to = account_on(&pool, uid, &format!("to-{uid}")).await;
        token(&pool, &sid, from, false, 0).await;
        let bound = || async {
            sqlx::query_scalar::<_, uuid::Uuid>(
                "SELECT account_id FROM session_tokens WHERE session_id = $1",
            )
            .bind(&sid)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let audited = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events WHERE session_id = $1 AND kind = $2",
            )
            .bind(&sid)
            .bind(kind::SESSION_ACCOUNT_SWITCHED)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let event = || Event::new(kind::SESSION_ACCOUNT_SWITCHED, Actor::User(uid)).session(&sid);

        let mut broken = event();
        // No such user: the audit insert violates its foreign key.
        broken.user_id = Some(uuid::Uuid::new_v4());
        assert!(super::commit_switch(&pool, &sid, from, to, uid, broken).await.is_err());
        assert_eq!(bound().await, from, "the move must not survive its audit row");
        assert_eq!(audited().await, 0);

        let recorded = super::commit_switch(&pool, &sid, from, to, uid, event()).await.unwrap();
        assert!(recorded.is_some());
        assert_eq!(bound().await, to);
        assert_eq!(audited().await, 1, "one move, one audit row");

        assert!(super::commit_switch(&pool, &sid, from, to, uid, event()).await.unwrap().is_none());
        assert_eq!(audited().await, 1, "a move that did not happen writes no audit row");
    }
}
