//! Archive-on-done for one-shot spawns (macros).
//!
//! A spawn that carries `auto_archive: true` leaves an intent row keyed by
//! its spawn key (the pre-minted session id for claude-code, the command id
//! for adapters that mint their own id). When the daemon registers the
//! session, the intent is claimed and moves to `sessions.metadata.auto_archive`.
//! The reaper then archives the session the first time the classifier reads
//! it as *done* without a failure and nothing nested under it is still live:
//! a session that asks a question, is stopped by hand, or fails stays on the
//! list so the human can look, and one waiting on its children is re-checked
//! each tick until the last of them is done. One with a message or a wake
//! still to come stays until that has been and gone.
//!
//! A live session is armed the same way from the composer ([`arm`]), with
//! the time it was armed: until an assistant message lands after that time,
//! the done it still reports is the turn before the message that armed it.
//!
//! The flag is consumed on archive, so un-archiving the session later does
//! not re-arm it.

use std::collections::{HashMap, HashSet};

use cctui_proto::classifier::{Bucket, ClassifyInput, PrStatus, classify};
use cctui_proto::models::SessionStatus;
use cctui_server_kernel::store::sessions::Child;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::context::SessionsContext;
use crate::live_sessions::live_sessions_predicate;
use crate::routes::sessions::ArchiveOutcome;
use crate::store::sessions::SessionRowStatus;

/// Unclaimed intents older than this are dropped: the spawn never registered.
const INTENT_TTL_SECS: i64 = 6 * 3600;
const BATCH: i64 = 100;

/// Whether something would be lost if the row of `sessions` were archived now:
/// a wake it set itself, or a message or event waiting for it. One that was sent
/// minutes ago counts until it is answered: its turn may not have begun.
///
/// An event that names its parent outlives the session: it comes back as a
/// follow-up. Not so the long wake of a subagent, which goes on in place. A
/// timer of an ended session cannot fire.
macro_rules! still_to_come_sql {
    () => {
        concat!(
            "(EXISTS (SELECT 1 FROM session_timers t WHERE t.session_id = sessions.id \
                   AND t.timer_at IS NOT NULL AND t.timer_prompt IS NOT NULL \
                   AND sessions.ended_at IS NULL) \
          OR EXISTS (SELECT 1 FROM inbox_lanes l JOIN inbox_events e ON e.lane_id = l.id \
                      WHERE l.session_id = sessions.id AND l.preset_id IS NULL \
                        AND NOT l.paused AND e.status IN ('pending', 'claimed') \
                        AND (e.parent_session_id IS NULL OR sessions.parent_id IS NOT NULL AND ",
            crate::followup::nests_under_parent!("sessions"),
            ")) \
          OR EXISTS (SELECT 1 FROM inbox_lanes l JOIN inbox_events e ON e.lane_id = l.id \
                      WHERE l.session_id = sessions.id AND l.preset_id IS NULL \
                        AND e.status = 'delivered' AND e.delivered_session_id = sessions.id \
                        AND e.delivered_at > now() - interval '10 minutes' \
                        AND NOT EXISTS (SELECT 1 FROM stream_events se \
                              WHERE se.session_id = sessions.id AND se.event_type = 'message' \
                                AND (se.payload->>'role' = 'assistant' \
                                     OR se.payload->>'type' = 'agentMessage') \
                                AND se.created_at > e.delivered_at)))"
        )
    };
}
pub(crate) use still_to_come_sql;

pub const STILL_TO_COME_SQL: &str = still_to_come_sql!();

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn still_to_come(pool: &sqlx::PgPool, session_id: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND ",
        still_to_come_sql!(),
        ")"
    ))
    .bind(session_id)
    .fetch_one(pool)
    .await
}

/// Remember that the session spawned under `spawn_key` wants archiving once
/// its first turn ends. Best-effort: a lost intent leaves the session listed.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn remember_intent<S: SessionsContext>(state: &S, spawn_key: &str) {
    if let Err(e) = cctui_telemetry::db::traced(
        "INSERT INTO session_auto_archive (spawn_key) VALUES ($1) ON CONFLICT (spawn_key) DO NOTHING",
        |sql| sqlx::query(sql).bind(spawn_key).execute(state.pool()),
    )
    .await
    {
        tracing::warn!(%spawn_key, error = %e, "could not record the auto-archive intent");
    }
}

/// Move a pending intent onto the session that just registered.
///
/// The session
/// is looked up by its own id and by the spawn key the adapter echoed, so
/// both pre-minted (claude-code) and self-minted (codex) ids resolve.
pub async fn claim_intent<S: SessionsContext>(
    state: &S,
    session_id: &str,
    spawn_key: Option<&str>,
) {
    let key = spawn_key.unwrap_or(session_id);
    let claimed = match sqlx::query_scalar::<_, String>(
        "DELETE FROM session_auto_archive WHERE spawn_key = $1 OR spawn_key = $2 RETURNING spawn_key",
    )
    .bind(session_id)
    .bind(key)
    .fetch_optional(state.pool())
    .await
    {
        Ok(row) => row.is_some(),
        Err(e) => {
            tracing::warn!(%session_id, error = %e, "auto-archive intent lookup failed");
            false
        }
    };
    if !claimed {
        return;
    }
    if let Err(e) = sqlx::query(
        "UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) || '{\"auto_archive\": true}'::jsonb \
         WHERE id = $1",
    )
    .bind(session_id)
    .execute(state.pool())
    .await
    {
        tracing::warn!(%session_id, error = %e, "could not flag the session for auto-archive");
    } else {
        tracing::info!(%session_id, "session armed for auto-archive on done");
    }
}

/// Arm (`enabled`) or disarm a session that is not archived. `false` when no
/// such session exists.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn arm(pool: &sqlx::PgPool, session_id: &str, enabled: bool) -> sqlx::Result<bool> {
    let sql = if enabled {
        "UPDATE sessions SET metadata = COALESCE(metadata, '{}'::jsonb) \
                - 'superseded' \
                || jsonb_build_object('auto_archive', true, 'auto_archive_armed_at', now()) \
          WHERE id = $1 AND status <> 'archived'"
    } else {
        "UPDATE sessions SET metadata = (COALESCE(metadata, '{}'::jsonb) \
                    - 'auto_archive_armed_at' - 'superseded') \
                || '{\"auto_archive\": false}'::jsonb \
          WHERE id = $1 AND status <> 'archived'"
    };
    let res = sqlx::query(sql).bind(session_id).execute(pool).await?;
    Ok(res.rows_affected() > 0)
}

/// Arm a session whose follow-up has taken over and that only waits for a
/// subagent in its process.
///
/// No reply of its own is still to come, and how its last turn ended holds nothing back: see [`superseded_is_over`].
pub async fn arm_superseded(pool: &sqlx::PgPool, session_id: &str) -> sqlx::Result<bool> {
    let res = sqlx::query(
        "UPDATE sessions SET metadata = (COALESCE(metadata, '{}'::jsonb) \
                    - 'auto_archive_armed_at' - 'auto_archive_woken_at') \
                || '{\"auto_archive\": true, \"superseded\": true}'::jsonb \
          WHERE id = $1 AND status <> 'archived'",
    )
    .bind(session_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

/// Whether a session armed by [`arm_superseded`] can go: nothing under it is
/// live, and it is neither in the middle of a turn nor asking something.
#[must_use]
pub fn superseded_is_over(tempo: Option<&str>, children_live: usize) -> bool {
    children_live == 0 && !matches!(tempo, Some("active" | "blocked"))
}

/// A session armed by [`arm`], or woken by its own timer, has replied since; one
/// armed at spawn and never woken has neither time and is never held back. Codex
/// messages are stored without a role.
const REPLIED_SINCE_ARMED_SQL: &str = "(COALESCE(metadata->>'auto_archive_armed_at', \
                                                 metadata->>'auto_archive_woken_at') IS NULL \
     OR EXISTS (SELECT 1 FROM stream_events se \
                 WHERE se.session_id = sessions.id AND se.event_type = 'message' \
                   AND (se.payload->>'role' = 'assistant' \
                        OR se.payload->>'type' = 'agentMessage') \
                   AND se.created_at > GREATEST( \
                        (sessions.metadata->>'auto_archive_armed_at')::timestamptz, \
                        (sessions.metadata->>'auto_archive_woken_at')::timestamptz)))";

/// A session nested under one being archived, with what it last reported.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct Nested {
    id: String,
    parent_id: Option<String>,
    status: String,
    ended: bool,
    tempo: Option<String>,
    agent_state: Option<String>,
    activity: Option<String>,
    soft_limit_reason: Option<String>,
    /// Ended because its daemon or machine went out of reach: it may still work.
    lost: bool,
    /// Its turn is over but it is not: a wake it set itself or a message sent
    /// for later is still to come, or what it asked for last is.
    due: bool,
}

impl Nested {
    /// Anything but a finished turn: working, waiting on someone or for its
    /// next wake, or not reported yet. A draft never started, so it is not
    /// waited on.
    fn live(&self) -> bool {
        let over =
            self.ended || matches!(self.status.as_str(), "ended" | "failed" | "archived" | "draft");
        if self.due && !over {
            return true;
        }
        let input = ClassifyInput {
            tempo: self.tempo.as_deref(),
            state: self.agent_state.as_deref(),
            activity: self.activity.as_deref(),
            children: &[],
            q: None,
            soft_limit_blocked: self.soft_limit_reason.as_deref(),
            ended: over,
        };
        classify(&input, &HashMap::<String, PrStatus<'_>>::new()) != Bucket::Done
    }
}

#[tracing::instrument(target = "otel", skip_all)]
async fn nested(pool: &sqlx::PgPool, ids: &[String]) -> sqlx::Result<Vec<Nested>> {
    sqlx::query_as(
        "SELECT id, parent_id, status, ended_at IS NOT NULL AS ended, tempo, agent_state, \
                activity, soft_limit_reason, \
                status = 'ended' AND COALESCE(end_reason IN ('daemon_lost', 'machine_offline'), \
                                              false) AS lost, \
                EXISTS (SELECT 1 FROM session_timers t WHERE t.session_id = sessions.id \
                         AND t.timer_at IS NOT NULL AND t.timer_prompt IS NOT NULL) \
                OR EXISTS (SELECT 1 FROM inbox_lanes l JOIN inbox_events e ON e.lane_id = l.id \
                            WHERE l.session_id = sessions.id AND NOT l.paused \
                              AND e.status IN ('pending', 'claimed')) \
                OR COALESCE((SELECT o.status = 'needs_input' FROM session_outcomes o \
                              WHERE o.session_id = sessions.id \
                              ORDER BY o.created_at DESC LIMIT 1), false) AS due \
           FROM sessions WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// `id` and its ancestors inside the tree, nearest first.
fn lineage<'a>(id: &'a str, parent: &HashMap<&'a str, &'a str>, cap: usize) -> Vec<&'a str> {
    let mut chain = vec![id];
    let mut cur = id;
    while let Some(&up) = parent.get(cur) {
        if chain.len() > cap || chain.contains(&up) {
            break;
        }
        chain.push(up);
        cur = up;
    }
    chain
}

/// The descendants an automatic archive leaves running: every live one, the
/// chain that nests it under the archived root, and everything under it.
#[must_use]
pub fn kept_alive(nodes: &[Nested]) -> HashSet<String> {
    let in_tree: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let parent: HashMap<&str, &str> = nodes
        .iter()
        .filter_map(|n| Some((n.id.as_str(), n.parent_id.as_deref()?)))
        .filter(|(_, p)| in_tree.contains(p))
        .collect();
    let live: HashSet<&str> = nodes.iter().filter(|n| n.live()).map(|n| n.id.as_str()).collect();
    let mut kept = HashSet::new();
    for node in nodes {
        let chain = lineage(&node.id, &parent, nodes.len());
        if chain.iter().any(|id| live.contains(id)) {
            kept.insert(node.id.clone());
        }
        if live.contains(node.id.as_str()) {
            kept.extend(chain.iter().map(|id| (*id).to_owned()));
        }
    }
    kept
}

/// [`kept_alive`] for `children`, read from the database. A failed read
/// keeps every child: an automatic archive never risks a live one.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn kept_alive_under(pool: &sqlx::PgPool, children: &[Child]) -> HashSet<String> {
    let ids: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
    if ids.is_empty() {
        return HashSet::new();
    }
    match nested(pool, &ids).await {
        Ok(nodes) => kept_alive(&nodes),
        Err(e) => {
            tracing::warn!(error = %e, "could not read the children's signals; keeping them all");
            ids.into_iter().collect()
        }
    }
}

/// `lost_too`: counts those whose daemon is out of reach as well.
async fn live_children(pool: &sqlx::PgPool, id: &str, lost_too: bool) -> sqlx::Result<usize> {
    let ids: Vec<String> =
        crate::store::sessions::descendants(pool, id).await?.into_iter().map(|c| c.id).collect();
    if ids.is_empty() {
        return Ok(0);
    }
    Ok(nested(pool, &ids).await?.iter().filter(|n| n.live() || lost_too && n.lost).count())
}

/// A flagged session is archived once the classifier reads it as done,
/// nothing says the turn failed and no child is still live. `activity` is the
/// agent's own verdict: `failure` and `stopped` (killed by hand) keep the
/// session listed.
///
/// An agent idle on a background shell or Monitor reports
/// `working`, which never reads as done.
#[allow(clippy::too_long_first_doc_paragraph)]
#[must_use]
pub fn should_archive(
    tempo: Option<&str>,
    agent_state: Option<&str>,
    activity: Option<&str>,
    soft_limit_blocked: Option<&str>,
    children_live: usize,
) -> bool {
    if children_live > 0 || matches!(activity, Some("failure" | "stopped")) {
        return false;
    }
    let bucket = crate::routes::sessions::bucket_from_signals(
        tempo,
        agent_state,
        activity,
        soft_limit_blocked,
        &[],
        &HashMap::new(),
    );
    bucket == Bucket::Done && cctui_proto::classifier::reports_finished(agent_state, activity)
}

type SignalRow = (String, Option<String>, Option<String>, Option<String>, Option<String>, bool);

/// Reaper tick: archive every flagged session that is done, and drop stale
/// unclaimed intents.
pub async fn sweep<S: SessionsContext>(state: &S) {
    run(state, None).await;
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn run<S: SessionsContext>(state: &S, owner: Option<Uuid>) {
    let cutoff = chrono::Utc::now() - chrono::Duration::seconds(INTENT_TTL_SECS);
    if let Err(e) = sqlx::query("DELETE FROM session_auto_archive WHERE created_at < $1")
        .bind(cutoff)
        .execute(state.pool())
        .await
    {
        tracing::warn!(error = %e, "auto-archive intent prune failed");
    }

    let sql = format!(
        "SELECT id, tempo, agent_state, activity, soft_limit_reason, \
                COALESCE(metadata->>'superseded' = 'true', false) FROM sessions \
             WHERE {} AND metadata->>'auto_archive' = 'true' \
               AND status <> ALL($2) \
               AND ($3::uuid IS NULL OR user_id = $3) \
               AND {REPLIED_SINCE_ARMED_SQL} \
               AND NOT (status = 'ended' AND metadata ? 'superseded' \
                        AND COALESCE(end_reason IN ('daemon_lost', 'machine_offline'), false)) \
               AND NOT {STILL_TO_COME_SQL} \
             LIMIT $1",
        live_sessions_predicate!()
    );
    let rows = match sqlx::query_as::<_, SignalRow>(sqlx::AssertSqlSafe(sql))
        .bind(BATCH)
        .bind(SessionRowStatus::names(SessionRowStatus::NOT_ARCHIVABLE))
        .bind(owner)
        .fetch_all(state.pool())
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "auto-archive sweep query failed");
            return;
        }
    };

    for (id, tempo, agent_state, activity, soft_limit, superseded) in rows {
        let children_live = match live_children(state.pool(), &id, superseded).await {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(session_id = %id, error = %e, "auto-archive child check failed");
                continue;
            }
        };
        let due = if superseded {
            superseded_is_over(tempo.as_deref(), children_live)
        } else {
            should_archive(
                tempo.as_deref(),
                agent_state.as_deref(),
                activity.as_deref(),
                soft_limit.as_deref(),
                children_live,
            )
        };
        if !due {
            continue;
        }
        // Consume the flag first so a failed archive is retried on the next
        // tick but an un-archive by the human is never undone.
        if let Err(e) = sqlx::query(
            "UPDATE sessions SET metadata = (COALESCE(metadata, '{}'::jsonb) \
                        - 'auto_archive_armed_at' - 'superseded') \
                    || '{\"auto_archive\": false}'::jsonb \
             WHERE id = $1",
        )
        .bind(&id)
        .execute(state.pool())
        .await
        {
            tracing::warn!(session_id = %id, error = %e, "could not clear the auto-archive flag");
            continue;
        }
        // Never forced: a session the human pinned since the spawn stays.
        match crate::routes::sessions::archive_one(
            state,
            &id,
            false,
            cctui_proto::adapter::RemoveInitiator::Automatic,
            crate::events::Actor::Reaper,
        )
        .await
        {
            Ok(ArchiveOutcome::Archived) => {
                tracing::info!(session_id = %id, "auto-archived a finished macro session");
            }
            Ok(ArchiveOutcome::SkippedPinned) => {
                tracing::info!(session_id = %id, "auto-archive skipped: session is pinned");
            }
            Err(e) => tracing::warn!(session_id = %id, error = %e, "auto-archive failed"),
        }
    }
}

/// When the idle-TTL sweep (`auto_archive_stale`) will archive a session:
/// `ttl_secs` after its last heartbeat, unless pinned, already archived, a
/// draft, or the sweep is disabled (`0`).
///
/// The caller leaves out a session with something [`still_to_come`].
#[must_use]
pub fn stale_archive_due(
    status: SessionStatus,
    pinned: bool,
    last_heartbeat: Option<DateTime<Utc>>,
    ttl_secs: u64,
) -> Option<DateTime<Utc>> {
    if ttl_secs == 0
        || pinned
        || matches!(status, SessionStatus::Archived | SessionStatus::Draft | SessionStatus::Queued)
    {
        return None;
    }
    last_heartbeat?.checked_add_signed(chrono::Duration::seconds(i64::try_from(ttl_secs).ok()?))
}

#[cfg(test)]
mod tests {
    use super::{Nested, kept_alive, should_archive, stale_archive_due, superseded_is_over};

    use cctui_proto::models::SessionStatus;

    #[test]
    fn stale_archive_is_due_one_ttl_after_the_last_heartbeat() {
        let hb = chrono::DateTime::parse_from_rfc3339("2026-09-24T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let due = stale_archive_due(SessionStatus::Inactive, false, Some(hb), 24 * 3600);
        assert_eq!(due, Some(hb + chrono::Duration::hours(24)));
        assert!(stale_archive_due(SessionStatus::Active, false, Some(hb), 3600).is_some());
    }

    #[test]
    fn stale_archive_never_due_for_protected_sessions() {
        let hb = Some(chrono::Utc::now());
        assert_eq!(stale_archive_due(SessionStatus::Inactive, true, hb, 3600), None);
        assert_eq!(stale_archive_due(SessionStatus::Archived, false, hb, 3600), None);
        assert_eq!(stale_archive_due(SessionStatus::Draft, false, hb, 3600), None);
        assert_eq!(stale_archive_due(SessionStatus::Inactive, false, hb, 0), None);
        assert_eq!(stale_archive_due(SessionStatus::Inactive, false, None, 3600), None);
    }

    #[test]
    fn archives_a_clean_done_turn() {
        assert!(should_archive(None, Some("stopped"), None, None, 0));
        assert!(should_archive(None, Some("done"), Some("success"), None, 0));
        assert!(should_archive(Some("idle"), None, Some("success"), None, 0));
    }

    #[test]
    fn keeps_working_blocked_and_failed_sessions() {
        assert!(!should_archive(None, None, None, None, 0));
        assert!(!should_archive(Some("idle"), Some("idle"), None, None, 0));
        assert!(!should_archive(Some("active"), Some("working"), None, None, 0));
        assert!(!should_archive(Some("blocked"), None, None, None, 0));
        assert!(!should_archive(None, Some("stopped"), None, Some("locked"), 0));
        assert!(!should_archive(None, Some("done"), Some("failure"), None, 0));
        assert!(!should_archive(None, Some("killed"), Some("stopped"), None, 0));
    }

    #[test]
    fn a_superseded_session_waits_for_its_turn_and_its_subagents_only() {
        assert!(superseded_is_over(Some("idle"), 0));
        assert!(superseded_is_over(None, 0), "a worker that is gone reports nothing");
        assert!(!superseded_is_over(Some("active"), 0));
        assert!(!superseded_is_over(Some("blocked"), 0), "it asks something");
        assert!(!superseded_is_over(Some("idle"), 1));
    }

    #[test]
    fn a_done_parent_waits_for_its_live_children() {
        assert!(!should_archive(Some("idle"), Some("done"), Some("success"), None, 1));
        assert!(!should_archive(None, Some("stopped"), None, None, 3));
        assert!(should_archive(Some("idle"), Some("done"), Some("success"), None, 0));
    }

    #[test]
    fn an_agent_idle_on_a_background_task_is_not_done() {
        assert!(!should_archive(Some("idle"), Some("working"), None, None, 0));
        assert!(!should_archive(Some("idle"), Some("running"), None, None, 0));
    }

    fn node(id: &str, parent: &str, tempo: Option<&str>, state: Option<&str>) -> Nested {
        Nested {
            id: id.to_owned(),
            parent_id: Some(parent.to_owned()),
            status: "active".to_owned(),
            tempo: tempo.map(str::to_owned),
            agent_state: state.map(str::to_owned),
            ..Nested::default()
        }
    }

    #[test]
    fn only_a_finished_child_reads_as_not_live() {
        assert!(node("w", "p", Some("active"), Some("working")).live());
        assert!(node("bg", "p", Some("idle"), Some("working")).live());
        assert!(node("q", "p", Some("blocked"), None).live());
        assert!(node("task", "p", None, None).live(), "an unreported Task subagent is running");
        assert!(!node("d", "p", Some("idle"), Some("done")).live());
        let mut ended = node("e", "p", Some("active"), Some("working"));
        ended.ended = true;
        assert!(!ended.live());
        for status in ["archived", "draft", "failed"] {
            let mut row = node("x", "p", None, None);
            row.status = status.to_owned();
            assert!(!row.live(), "{status}");
        }
    }

    #[test]
    fn an_automatic_archive_keeps_a_live_child_its_chain_and_its_subtree() {
        let nodes = [
            node("done-kid", "root", Some("idle"), Some("done")),
            node("mid", "root", Some("idle"), Some("done")),
            node("working", "mid", Some("active"), Some("working")),
            node("under-working", "working", Some("idle"), Some("done")),
            node("done-sibling", "mid", Some("idle"), Some("done")),
        ];
        let mut kept: Vec<String> = kept_alive(&nodes).into_iter().collect();
        kept.sort();
        assert_eq!(kept, ["mid", "under-working", "working"]);
        assert!(kept_alive(&nodes[..1]).is_empty());
    }
}
