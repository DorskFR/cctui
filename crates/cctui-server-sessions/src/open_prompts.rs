//! Prompts an agent is blocked on. The table is the shared truth; each pod's
//! [`PermissionStore`] follows it, so a restart or a missed relay loses none.

use crate::bus::BusError;
use cctui_proto::adapter::{AdapterCommand, WORKSPACE_TRUST_TOOL};
use cctui_proto::ws::{DaemonFrameDown, ServerEvent};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use sqlx::types::Json;

use crate::context::SessionsContext;
use crate::routes::permissions::PendingPermission;
use crate::ws::raised;
use cctui_server_kernel::notify_types::PromptAnswered;

/// Longer than the daemon's permission hook waits for an answer (`PERM_HOOK_WAIT`),
/// which then lets the agent's own prompt take over. Its worker does not report
/// `blocked` meanwhile and may have several hooks waiting, so only their age says
/// they are over where the daemon did not.
const HOOK_WAIT_HOURS: i32 = 25;
/// Longest a prompt is kept with neither an answer nor the end of its session.
const KEEP_DAYS: i32 = 7;

/// `(session, kind, request)` of a prompt event, raised or settled.
fn key(event: &ServerEvent) -> Option<(&str, &'static str, &str)> {
    match event {
        ServerEvent::PermissionRequest { session_id, request_id, .. }
        | ServerEvent::PermissionResolved { session_id, request_id } => {
            Some((session_id, "permission", request_id))
        }
        ServerEvent::AskQuestion { session_id, .. } | ServerEvent::AskResolved { session_id } => {
            Some((session_id, "question", ""))
        }
        ServerEvent::PlanRequest { session_id, .. } | ServerEvent::PlanResolved { session_id } => {
            Some((session_id, "plan", ""))
        }
        _ => None,
    }
}

/// A Claude Code worker shows one permission prompt at a time and numbers them
/// `<worker>#perm<n>`; the count starts at the daemon's start time.
fn worker_slot(request_id: &str) -> Option<&str> {
    request_id.rsplit_once("#perm").map(|(worker, _)| worker)
}

#[tracing::instrument(target = "otel", skip_all)]
async fn save(pool: &PgPool, event: &ServerEvent) -> sqlx::Result<()> {
    let Some((session, kind, request)) = key(event) else { return Ok(()) };
    sqlx::query(
        "INSERT INTO open_prompts (session_id, kind, request_id, event) \
         SELECT $1, $2, $3, $4 WHERE EXISTS (SELECT 1 FROM sessions WHERE id = $1) \
         ON CONFLICT (session_id, kind, request_id) \
         DO UPDATE SET event = EXCLUDED.event, raised_at = now() \
         WHERE open_prompts.event IS DISTINCT FROM EXCLUDED.event",
    )
    .bind(session)
    .bind(kind)
    .bind(request)
    .bind(Json(event))
    .execute(pool)
    .await
    .map(drop)
}

#[tracing::instrument(target = "otel", skip_all)]
async fn delete(pool: &PgPool, event: &ServerEvent) -> sqlx::Result<()> {
    let Some((session, kind, request)) = key(event) else { return Ok(()) };
    sqlx::query("DELETE FROM open_prompts WHERE session_id = $1 AND kind = $2 AND request_id = $3")
        .bind(session)
        .bind(kind)
        .bind(request)
        .execute(pool)
        .await
        .map(drop)
}

/// Park a prompt and show it to every client.
pub async fn raise<S: SessionsContext>(state: &S, event: ServerEvent) {
    if let ServerEvent::PermissionRequest { session_id, request_id, .. } = &event
        && let Some(worker) = worker_slot(request_id)
    {
        let replaced: Vec<String> = {
            let store = state.permission_store().read().await;
            store
                .list_pending()
                .into_iter()
                .filter(|p| p.session_id == *session_id && p.request_id != *request_id)
                .filter(|p| worker_slot(&p.request_id) == Some(worker))
                .map(|p| p.request_id)
                .collect()
        };
        for request_id in replaced {
            let session_id = session_id.clone();
            settle(state, ServerEvent::PermissionResolved { session_id, request_id }).await;
        }
    }
    state.permission_store().write().await.apply(&event, Utc::now());
    if let Err(e) = save(state.pool(), &event).await {
        tracing::error!("open prompt not saved: {e}");
    }
    publish(state, event).await;
}

/// Drop a prompt that was answered or went away, and tell every client.
pub async fn settle<S: SessionsContext>(state: &S, event: ServerEvent) {
    state.permission_store().write().await.apply(&event, Utc::now());
    if let Err(e) = delete(state.pool(), &event).await {
        tracing::error!("open prompt not removed: {e}");
    }
    publish(state, event).await;
}

/// Close the cards of `session_id`'s permission hooks that are not in `held`: their hooks ended
/// while nobody could say so.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn settle_all_but<S: SessionsContext>(state: &S, session_id: &str, held: &[String]) {
    let pending = state.permission_store().read().await.list_pending();
    for card in pending {
        if card.session_id == session_id
            && worker_slot(&card.request_id).is_none()
            && !held.contains(&card.request_id)
        {
            let (session_id, request_id) = (card.session_id, card.request_id);
            tracing::info!(%session_id, %request_id, "no hook waits for this answer any more");
            settle(state, ServerEvent::PermissionResolved { session_id, request_id }).await;
        }
    }
}

async fn publish<S: SessionsContext>(state: &S, event: ServerEvent) {
    let session = key(&event).map(|(session, ..)| session.to_owned());
    state.bus().publish_server(event);
    if let Some(session) = session {
        state.prompts_changed(&session).await;
    }
}

/// Why an answer reached no question, as the client hears it. The webui has words
/// for each in `webui/src/lib/ws/refusedAnswer.ts`.
pub const NOT_PENDING: &str = "permission_not_pending";
pub const SESSION_GONE: &str = "permission_session_gone";
pub const UNBOUND: &str = "permission_unbound";
/// Nothing took the answer, and the question is open again.
pub const UNDELIVERED: &str = "Permission response could not be delivered";

/// Claim the open permission an answer is for. One that only the table knows, after a
/// restart or a relay that got lost, is taken from there.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub(crate) async fn take<S: SessionsContext>(
    state: &S,
    session_id: &str,
    request_id: &str,
) -> Result<PendingPermission, &'static str> {
    let store = state.permission_store();
    if let Ok(taken) = crate::ws::take_permission(store, session_id, request_id).await {
        return Ok(taken);
    }
    let event: Option<Json<ServerEvent>> = sqlx::query_scalar(
        "SELECT event FROM open_prompts \
          WHERE session_id = $1 AND kind = 'permission' AND request_id = $2",
    )
    .bind(session_id)
    .bind(request_id)
    .fetch_optional(state.pool())
    .await
    .map_err(|e| {
        tracing::error!("open prompt not looked up: {e}");
        "the open questions could not be read, try again"
    })?;
    let Json(event) = event.ok_or(NOT_PENDING)?;
    {
        let mut store = store.write().await;
        // Answered here a moment ago; its row goes once the answer is out.
        if store.is_settled(session_id, request_id) {
            return Err(NOT_PENDING);
        }
        store.apply(&event, Utc::now());
    }
    crate::ws::take_permission(store, session_id, request_id).await
}

/// Send a person's answer to the agent's machine. The prompt closes unless
/// nothing there could take the answer; `parked` is then put back.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn deliver<S: SessionsContext>(
    state: &S,
    session_id: String,
    request_id: String,
    allow: bool,
    option_id: Option<String>,
    parked: PendingPermission,
    require_bound: bool,
) -> Result<(), &'static str> {
    let command = AdapterCommand::PermissionResponse {
        local_id: session_id.clone(),
        request_id: request_id.clone(),
        allow,
        option_id,
    };
    let delivery = if require_bound {
        match crate::bus::resolve_session(state.pool(), &session_id).await {
            Ok((adapter_id, machine)) => {
                let frame = DaemonFrameDown::Command {
                    adapter_id,
                    command: Box::new(command),
                    trace: None,
                };
                state.bus().command_bound_permission(machine, &session_id, frame).await
            }
            Err(err) => Err(err),
        }
    } else {
        crate::bus::dispatch(state, &session_id, command).await
    };
    if let Err(err) = delivery {
        tracing::warn!(%session_id, %err, "permission answer not delivered");
        if matches!(err, BusError::NotFound | BusError::NoAdapter) {
            settle(state, ServerEvent::PermissionResolved { session_id, request_id }).await;
            return Err(SESSION_GONE);
        }
        if !state.permission_store().write().await.restore(parked.clone()) {
            return Err(NOT_PENDING);
        }
        state.bus().publish_server(raised(parked));
        return Err(if matches!(err, BusError::PermissionUnbound) { UNBOUND } else { UNDELIVERED });
    }
    settle(state, ServerEvent::PermissionResolved { session_id, request_id }).await;
    Ok(())
}

/// Answer the permission prompt a notice of `seen_at` stands for with a plain
/// yes or no.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn answer<S: SessionsContext>(
    state: &S,
    session_id: &str,
    request_id: &str,
    seen_at: DateTime<Utc>,
    allow: bool,
) -> sqlx::Result<PromptAnswered> {
    let event: Option<Json<ServerEvent>> = sqlx::query_scalar(
        "SELECT event FROM open_prompts WHERE session_id = $1 AND kind = 'permission' \
           AND request_id = $2 AND raised_at <= $3",
    )
    .bind(session_id)
    .bind(request_id)
    .bind(seen_at)
    .fetch_optional(state.pool())
    .await?;
    let Some(Json(ServerEvent::PermissionRequest { options, tool_name, .. })) = event else {
        return Ok(PromptAnswered::Gone);
    };
    if tool_name == WORKSPACE_TRUST_TOOL {
        return Ok(PromptAnswered::Gone);
    }
    let kind = if allow { "allow_once" } else { "reject_once" };
    let option = options.iter().find(|o| o.kind == kind).map(|o| o.option_id.clone());
    if option.is_none() && !options.is_empty() {
        return Ok(PromptAnswered::Gone);
    }
    let (session, request) = (session_id.to_owned(), request_id.to_owned());
    let Ok(parked) = take(state, session_id, request_id).await else {
        return Ok(PromptAnswered::Gone);
    };
    Ok(answered(deliver(state, session, request, allow, option, parked, false).await))
}

fn answered(delivery: Result<(), &'static str>) -> PromptAnswered {
    match delivery {
        Ok(()) => PromptAnswered::Sent,
        Err(NOT_PENDING | SESSION_GONE) => PromptAnswered::Gone,
        Err(_) => PromptAnswered::Undelivered,
    }
}

/// Answer a folder-trust prompt. Only for a caller that decided on this folder,
/// never for a plain yes to a notice.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn answer_trust<S: SessionsContext>(
    state: &S,
    session_id: &str,
    request_id: &str,
    allow: bool,
) -> sqlx::Result<PromptAnswered> {
    let Ok(parked) = take(state, session_id, request_id).await else {
        return Ok(PromptAnswered::Gone);
    };
    let (session, request) = (session_id.to_owned(), request_id.to_owned());
    Ok(answered(deliver(state, session, request, allow, None, parked, false).await))
}

/// Take over a prompt event from another pod. It is written here as well: a pod
/// of the previous release tells its peers but does not know the table.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn mirror<S: SessionsContext>(state: &S, event: &ServerEvent) {
    let Some((session, _, request)) = key(event) else { return };
    let raised = matches!(
        event,
        ServerEvent::PermissionRequest { .. }
            | ServerEvent::AskQuestion { .. }
            | ServerEvent::PlanRequest { .. }
    );
    let settled_here = {
        let mut store = state.permission_store().write().await;
        let settled = raised && store.is_settled(session, request);
        if !settled {
            store.apply(event, Utc::now());
        }
        settled
    };
    let written = match (raised, settled_here) {
        (true, true) => Ok(()),
        (true, false) => save(state.pool(), event).await,
        (false, _) => delete(state.pool(), event).await,
    };
    if let Err(e) = written {
        tracing::error!("relayed prompt not stored: {e}");
    }
}

fn resolution(session_id: String, kind: &str, request_id: String) -> ServerEvent {
    match kind {
        "question" => ServerEvent::AskResolved { session_id },
        "plan" => ServerEvent::PlanResolved { session_id },
        _ => ServerEvent::PermissionResolved { session_id, request_id },
    }
}

/// Prompts nobody can answer any more: the session is over, or its agent went
/// on without the daemon seeing the prompt close. A session whose daemon is
/// away is still blocked when it returns, and its prompt is not raised again.
/// Only Claude Code reports `blocked`, so for other agents a later message says
/// nothing about the prompt. A machine that is back for minutes without the session
/// was restarted, and its hooks with it.
#[tracing::instrument(target = "otel", skip_all)]
async fn dead(pool: &PgPool) -> sqlx::Result<Vec<(String, String, String)>> {
    sqlx::query_as(
        "SELECT p.session_id, p.kind, p.request_id \
         FROM open_prompts p JOIN sessions s ON s.id = p.session_id \
         LEFT JOIN machines m ON m.id = s.machine_uuid \
         WHERE s.status = 'archived' \
            OR (s.status IN ('ended', 'failed') \
                AND COALESCE(s.end_reason, '') NOT IN ('daemon_lost', 'machine_offline')) \
            OR p.raised_at < now() - make_interval(days => $1) \
            OR (s.adapter_id = 'claude-code' AND p.kind = 'permission' \
                AND p.request_id NOT LIKE '%#perm%' \
                AND (p.raised_at < now() - make_interval(hours => $3) \
                     OR (s.status = 'ended' \
                         AND m.last_seen_at > s.ended_at + interval '5 minutes'))) \
            OR (p.request_id LIKE '%#perm%' AND p.event ->> 'tool_name' <> $2 \
                AND s.tempo IS DISTINCT FROM 'blocked' \
                AND p.raised_at < now() - interval '1 minute') \
            OR (s.adapter_id = 'claude-code' AND p.kind IN ('question', 'plan') \
                AND s.tempo IS DISTINCT FROM 'blocked' \
                AND p.raised_at < now() - interval '1 minute' \
                AND EXISTS (SELECT 1 FROM stream_events e \
                             WHERE e.session_id = p.session_id AND e.event_type = 'message' \
                               AND e.created_at > p.raised_at \
                               AND COALESCE(to_timestamp((e.payload ->> 'ts')::float8 / 1000), \
                                            e.created_at) > p.raised_at + interval '30 seconds'))",
    )
    .bind(KEEP_DAYS)
    .bind(WORKSPACE_TRUST_TOOL)
    .bind(HOOK_WAIT_HOURS)
    .fetch_all(pool)
    .await
}

/// Every open prompt, oldest first.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn list(pool: &PgPool) -> sqlx::Result<Vec<(ServerEvent, DateTime<Utc>)>> {
    let rows: Vec<(serde_json::Value, DateTime<Utc>)> =
        sqlx::query_as("SELECT event, raised_at FROM open_prompts ORDER BY raised_at, session_id")
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(event, at)| match serde_json::from_value(event) {
            Ok(event) => Some((event, at)),
            Err(e) => {
                tracing::warn!("open prompt not readable: {e}");
                None
            }
        })
        .collect())
}

/// Close dead prompts, then [`load`].
#[tracing::instrument(target = "otel", skip_all)]
pub async fn sweep<S: SessionsContext>(state: &S) {
    match dead(state.pool()).await {
        Ok(rows) => {
            for (session_id, kind, request_id) in rows {
                settle(state, resolution(session_id, &kind, request_id)).await;
            }
        }
        Err(e) => tracing::error!("db error (dead prompts): {e}"),
    }
    load(state).await;
}

/// Bring this pod's store in line with the table.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn load<S: SessionsContext>(state: &S) {
    let asked = Utc::now();
    match list(state.pool()).await {
        Ok(open) => state.permission_store().write().await.follow(&open, asked),
        Err(e) => tracing::error!("db error (open prompts): {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_requests_share_a_slot() {
        assert_eq!(worker_slot("ab12#perm3"), Some("ab12"));
        assert_eq!(worker_slot("call_7f"), None);
    }
}
