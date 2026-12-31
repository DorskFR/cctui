use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::keepalive::{at_rest_sql, turn_cut_off_sql};
use crate::outbox::{CLAIM_LEASE_SECS, MAX_ATTEMPTS, Retry, retry_after_failure};

/// The most events of one turn on a lane without a preset, which sets its own.
pub const MAX_BATCH: i64 = 20;

/// An event can start a follow-up for 24 hours after its scheduled delivery. What a person
/// wrote has no such limit.
pub(crate) const FOLLOWUP_MAX_AGE: chrono::TimeDelta = chrono::TimeDelta::hours(24);

pub(crate) fn followup_is_fresh(deliver_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    deliver_at >= now - FOLLOWUP_MAX_AGE
}

pub(super) fn batch_followup_is_fresh(events: &[BatchEvent]) -> bool {
    let now = Utc::now();
    events.iter().all(|event| {
        event.source == super::Source::Human.as_str() || followup_is_fresh(event.not_before, now)
    })
}

/// Why an event that was too old is `dead`.
pub const OVERDUE: &str = "more than 24 hours past its delivery time, and delivering it would \
     start a follow-up of an archived session. Retry it to send it anyway.";

/// SQL: delivering event `e` would start a follow-up it is too old for: its session is
/// archived or gone. In a live session it still counts, also in a live follow-up. A batch
/// tried before is left to its delivery, which first looks whether that attempt landed.
const OVERDUE_SQL: &str = "e.source <> 'human' AND e.batch_id IS NULL \
    AND e.not_before < now() - $1::bigint * interval '1 second' \
    AND (s.status = 'archived' OR (s.id IS NULL AND l.key LIKE 'session:%'))";

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ClaimedLane {
    pub id: Uuid,
    pub user_id: Uuid,
    pub key: String,
    pub preset_id: Option<Uuid>,
    pub session_id: Option<String>,
    pub session_status: Option<String>,
    pub spawn_command_id: Option<Uuid>,
    pub claim_token: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct BatchEvent {
    pub seq: i64,
    pub user_id: Uuid,
    pub source: String,
    pub body: String,
    pub sealed_body: Option<String>,
    pub parent_session_id: Option<String>,
    pub attempts: i32,
    pub batch_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub not_before: DateTime<Utc>,
    pub claim_token: Uuid,
}

/// One claim of a batch: `batch_id` names the delivery, `token` this attempt
/// at it. Settling needs both, so a stalled owner cannot settle its successor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub batch_id: Uuid,
    pub token: Uuid,
}

impl BatchEvent {
    #[must_use]
    pub const fn held(&self) -> Held {
        Held { batch_id: self.batch_id, token: self.claim_token }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LaneFilter {
    pub lane: Option<Uuid>,
    /// A daemon that just connected: its queued spawns are reachable before
    /// its first heartbeat lands.
    pub machine: Option<Uuid>,
}

/// SQL: session `s` works, or its last reply left something to the user.
macro_rules! busy_or_asking_sql {
    () => {
        "(COALESCE(s.tempo, '') IN ('blocked', 'active') \
          OR COALESCE(s.agent_state, '') IN ('working', 'running'))"
    };
}
pub(crate) use busy_or_asking_sql;

/// SQL: event `e` of lane `l` need not wait until the user has answered the
/// question the last reply of session `s` ended with.
///
/// So do a message the user scheduled, the wake the agent set itself, and a
/// scheduled run that starts a session of its own because `s` is past the reuse
/// window. Any other event would take the session out of the user's sight, with
/// the question unanswered. A batch taken before goes whole or not at all.
macro_rules! passes_a_question_sql {
    () => {
        "((e.source = 'human' AND e.payload->>'kind' = 'scheduled_message') \
          OR ((e.source = 'timer' AND e.parent_session_id = s.id \
               OR e.source = 'schedule' AND EXISTS (SELECT 1 FROM presets p \
                    WHERE p.id = l.preset_id \
                      AND s.last_heartbeat < now() - make_interval(secs => p.fresh_secs))) \
              AND NOT EXISTS (SELECT 1 FROM inbox_events o WHERE o.batch_id = e.batch_id \
                    AND (o.source, o.parent_session_id) \
                        IS DISTINCT FROM (e.source, e.parent_session_id))))"
    };
}

/// SQL: event `e` is a message the user scheduled, and session `s` only counts as
/// ended because its machine is away. It is revived when the machine is back, so
/// the message waits, but not for ever: after a week it fails like any other. One
/// that approves a change waits only once that is made.
macro_rules! waits_for_the_machine_sql {
    () => {
        "COALESCE(e.source = 'human' AND e.payload->>'kind' = 'scheduled_message' \
            AND e.not_before > now() - interval '7 days' \
            AND s.status = 'ended' AND s.end_reason IN ('daemon_lost', 'machine_offline') \
            AND NOT EXISTS (SELECT 1 FROM schedule_proposals p WHERE p.answer_event = e.id \
                              AND p.approved AND p.settled_at IS NULL), false)"
    };
}

/// SQL: event `e` is a person's answer to an item of the "needs you" list, and session `s`
/// has no prompt open. The page shows it as sent, so it goes into a running turn.
macro_rules! answers_an_item_sql {
    () => {
        "(COALESCE(e.source = 'human' AND e.payload->>'origin' = 'user_action', false) \
          AND NOT EXISTS (SELECT 1 FROM open_prompts q WHERE q.session_id = s.id))"
    };
}

/// Apply the same gate when taking the lane and when taking its events. A turn
/// can start after the lane was taken, including in an inactive session whose
/// daemon has not sent a fresh heartbeat yet. A turn that was cut off holds nothing,
/// whatever state the session reported last. An open prompt is as quiet as one, and
/// everything waits for its answer: typed into it, an event would dismiss it.
macro_rules! can_take_event_sql {
    () => {
        concat!(
            "(NOT ",
            waits_for_the_machine_sql!(),
            " AND (s.id IS NULL OR s.status IN ('ended', 'archived', 'failed') \
                OR (s.status = 'inactive' AND ",
            turn_cut_off_sql!(),
            " AND NOT EXISTS (SELECT 1 FROM open_prompts q WHERE q.session_id = s.id)) \
                OR (s.soft_limit_reason IS NULL AND (",
            answers_an_item_sql!(),
            " OR ",
            at_rest_sql!(),
            " AND (s.status = 'inactive' OR ",
            turn_cut_off_sql!(),
            " OR NOT ",
            busy_or_asking_sql!(),
            " OR ",
            passes_a_question_sql!(),
            ")))))"
        )
    };
}

/// Dead-letters what is too old to start a follow-up, before the lanes are taken, so that
/// it neither waits unseen nor takes a fresh event of its lane down with it. The lanes, one
/// batch for each.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn drop_overdue(pool: &PgPool, filter: LaneFilter) -> sqlx::Result<Vec<(Uuid, Uuid)>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH overdue AS ( \
            SELECT e.id, e.lane_id FROM inbox_events e \
            JOIN inbox_lanes l ON l.id = e.lane_id \
            LEFT JOIN sessions s ON s.id = l.session_id \
            WHERE e.status = 'pending' AND NOT l.paused \
              AND (l.claimed_until IS NULL OR l.claimed_until < now()) \
              AND ($2::uuid IS NULL OR l.id = $2) \
              AND ($3::uuid IS NULL OR s.machine_uuid = $3) \
              AND {OVERDUE_SQL} \
            FOR UPDATE OF e SKIP LOCKED), \
         batches AS ( \
            SELECT lane_id, gen_random_uuid() AS batch_id FROM overdue GROUP BY lane_id), \
         dropped AS ( \
            UPDATE inbox_events e SET status = 'dead', last_error = $4, batch_id = b.batch_id \
            FROM overdue o JOIN batches b ON b.lane_id = o.lane_id WHERE e.id = o.id \
            RETURNING e.lane_id, e.batch_id) \
         SELECT DISTINCT lane_id, batch_id FROM dropped",
    )))
    .bind(FOLLOWUP_MAX_AGE.num_seconds())
    .bind(filter.lane)
    .bind(filter.machine)
    .bind(OVERDUE)
    .fetch_all(pool)
    .await
}

/// The outer lease predicate is what keeps two replicas from both winning a lane.
/// The mid-turn gates read only a live session: a dead one keeps whatever
/// `agent_state` it last reported, and its lane resolves to a fresh run anyway.
const CLAIM_LANES_SQL: &str = concat!(
    "WITH due AS ( \
        SELECT l.id FROM inbox_lanes l \
        LEFT JOIN sessions s ON s.id = l.session_id \
        LEFT JOIN machines m ON m.id = s.machine_uuid \
        WHERE NOT l.paused \
          AND ($2::uuid IS NULL OR l.id = $2) \
          AND ($3::uuid IS NULL OR s.machine_uuid = $3) \
          AND (l.claimed_until IS NULL OR l.claimed_until < now()) \
          AND EXISTS (SELECT 1 FROM inbox_events e \
                      WHERE e.lane_id = l.id AND e.status = 'pending' AND e.not_before <= now() \
                        AND (e.next_attempt_at <= now() \
                             OR ($3::uuid IS NOT NULL AND s.status = 'queued')) \
                        AND ",
    can_take_event_sql!(),
    ") \
          AND (s.status IS DISTINCT FROM 'queued' OR $3::uuid IS NOT NULL \
               OR m.last_seen_at > now() - $4::bigint * interval '1 second') \
        ORDER BY l.claimed_until NULLS FIRST \
        LIMIT $1 \
        FOR UPDATE OF l SKIP LOCKED) \
    UPDATE inbox_lanes l SET claimed_until = now() + $5::bigint * interval '1 second', \
                             claim_token = gen_random_uuid() \
    FROM due \
    WHERE l.id = due.id AND (l.claimed_until IS NULL OR l.claimed_until < now()) \
    RETURNING l.id, l.user_id, l.key, l.preset_id, l.session_id, \
              (SELECT status FROM sessions WHERE id = l.session_id) AS session_status, \
              l.spawn_command_id, l.claim_token"
);

#[tracing::instrument(target = "otel", skip_all)]
pub async fn claim_lanes(
    pool: &PgPool,
    limit: i64,
    filter: LaneFilter,
) -> sqlx::Result<Vec<ClaimedLane>> {
    sqlx::query_as(CLAIM_LANES_SQL)
        .bind(limit)
        .bind(filter.lane)
        .bind(filter.machine)
        .bind(cctui_server_kernel::dispatch_types::ONLINE_SECS)
        .bind(CLAIM_LEASE_SECS)
        .fetch_all(pool)
        .await
}

/// A batch stranded by a crashed replica is taken again whole, under its old
/// `batch_id`, so the turn dedupe absorbs a redelivery. Otherwise every due
/// event joins a fresh batch, up to the `max_batch` of the lane's preset.
///
/// Of a session that asks the user something, only the events that need not
/// wait for the answer.
/// A new batch says something else than the one its events were in, so it takes no command over.
const CLAIM_BATCH_SQL: &str = concat!(
    "WITH due AS ( \
        SELECT e.id, e.seq, e.batch_id FROM inbox_events e \
        JOIN inbox_lanes l ON l.id = e.lane_id \
        LEFT JOIN sessions s ON s.id = l.session_id \
        WHERE e.lane_id = $1 AND e.status = 'pending' AND e.not_before <= now() \
          AND (e.next_attempt_at <= now() OR s.status = 'queued') \
          AND ",
    can_take_event_sql!(),
    "), \
    stranded AS ( \
        SELECT batch_id FROM due WHERE batch_id IS NOT NULL ORDER BY seq LIMIT 1), \
    pick AS ( \
        SELECT id FROM inbox_events \
        WHERE id IN (SELECT id FROM due) AND status = 'pending' \
          AND (expires_at IS NULL OR expires_at > now()) \
          AND batch_id IS NOT DISTINCT FROM (SELECT batch_id FROM stranded) \
        ORDER BY seq \
        LIMIT CASE WHEN EXISTS (SELECT 1 FROM stranded) THEN NULL \
                   ELSE COALESCE((SELECT p.max_batch FROM inbox_lanes l \
                                    JOIN presets p ON p.id = l.preset_id \
                                   WHERE l.id = $1)::bigint, $2) END \
        FOR UPDATE SKIP LOCKED) \
    UPDATE inbox_events e \
    SET status = 'claimed', batch_id = COALESCE(e.batch_id, $3), claim_token = $5, \
        command_id = CASE WHEN e.batch_id IS NOT NULL THEN e.command_id END, \
        next_attempt_at = now() + $4::bigint * interval '1 second' \
    FROM pick WHERE e.id = pick.id \
    RETURNING e.seq, e.user_id, e.source, e.body, e.sealed_body, e.parent_session_id, \
              e.attempts, e.batch_id, e.created_at, e.not_before, e.claim_token"
);

pub async fn claim_batch(pool: &PgPool, lane_id: Uuid) -> sqlx::Result<Vec<BatchEvent>> {
    let mut events: Vec<BatchEvent> = sqlx::query_as(CLAIM_BATCH_SQL)
        .bind(lane_id)
        .bind(MAX_BATCH)
        .bind(Uuid::new_v4())
        .bind(CLAIM_LEASE_SECS)
        .bind(Uuid::new_v4())
        .fetch_all(pool)
        .await?;
    events.sort_by_key(|e| e.seq);
    Ok(events)
}

pub async fn release_lane(pool: &PgPool, lane_id: Uuid, token: Uuid) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_lanes SET claimed_until = NULL, claim_token = NULL \
         WHERE id = $1 AND claim_token = $2",
    )
    .bind(lane_id)
    .bind(token)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn mark_delivered(
    pool: &PgPool,
    held: Held,
    session_id: &str,
    delivered_as: &str,
) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_events \
         SET status = 'delivered', delivered_at = now(), delivered_session_id = $3, \
             delivered_as = $4, last_error = NULL \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .bind(session_id)
    .bind(delivered_as)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn defer(pool: &PgPool, held: Held) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_events SET status = 'pending', next_attempt_at = now(), claim_token = NULL \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// How soon a start that waits for its machine is tried again when nothing says earlier that the
/// machine is back.
const WAIT_SECS: i64 = 30;

/// Back to pending without spending an attempt. `Some(machine)` when the machine made a new
/// connection while the try, begun `tried` ago, held the lane: what woke the lane then found it
/// taken.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn wait(
    pool: &PgPool,
    held: Held,
    why: &str,
    tried: std::time::Duration,
) -> sqlx::Result<Option<Uuid>> {
    sqlx::query(
        "UPDATE inbox_events SET status = 'pending', claim_token = NULL, last_error = $3, \
             next_attempt_at = now() + $4::bigint * interval '1 second' \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .bind(why)
    .bind(WAIT_SECS)
    .execute(pool)
    .await?;
    sqlx::query_scalar(
        "SELECT s.machine_uuid FROM inbox_events i JOIN inbox_lanes l ON l.id = i.lane_id \
             JOIN sessions s ON s.id = l.session_id \
             JOIN events e ON e.machine_id = s.machine_uuid \
         WHERE i.batch_id = $1 AND i.status = 'pending' AND e.kind = $2 AND false \
           AND e.occurred_at > now() - make_interval(secs => $3) \
         LIMIT 1",
    )
    .bind(held.batch_id)
    .bind(cctui_server_kernel::events::kind::MACHINE_DAEMON_CONNECTED)
    .bind(tried.as_secs_f64())
    .fetch_optional(pool)
    .await
}

/// Each event counts the attempt against its own budget.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn mark_dead(
    pool: impl sqlx::PgExecutor<'_>,
    held: Held,
    reason: &str,
) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_events SET status = 'dead', attempts = attempts + 1, last_error = $3 \
         WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2",
    )
    .bind(held.batch_id)
    .bind(held.token)
    .bind(reason)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// A retried batch is dissolved so newer events can join the next one.
/// `None` when the claim was no longer held.
pub async fn record_failure(pool: &PgPool, held: Held, err: &str) -> sqlx::Result<Option<Retry>> {
    retry_batch(pool, held, err, false).await
}

/// A batch whose delivery may have landed keeps its `batch_id`, so the next
/// attempt can look the earlier one up before sending again.
pub async fn record_ambiguous_failure(
    pool: impl sqlx::PgExecutor<'_>,
    held: Held,
    err: &str,
) -> sqlx::Result<Option<Retry>> {
    retry_batch(pool, held, err, true).await
}

/// Every event spends one of its own attempts: only those out of budget are
/// dead-lettered. The survivors share one delay, set by the most-tried of them.
const RETRY_BATCH_SQL: &str = "\
    WITH live AS ( \
        SELECT max(attempts) AS attempts FROM inbox_events \
        WHERE batch_id = $1 AND status = 'claimed' AND claim_token = $2 \
          AND attempts + 1 < $6) \
    UPDATE inbox_events e \
    SET attempts = e.attempts + 1, last_error = $3, \
        status = CASE WHEN e.attempts + 1 >= $6 THEN 'dead' ELSE 'pending' END, \
        batch_id = CASE WHEN $4 OR e.attempts + 1 >= $6 THEN e.batch_id END, \
        claim_token = NULL, \
        next_attempt_at = CASE WHEN e.attempts + 1 >= $6 THEN e.next_attempt_at \
            ELSE now() + ($5::bigint[])[(SELECT attempts FROM live) + 1] \
                         * interval '1 second' END \
    WHERE e.batch_id = $1 AND e.status = 'claimed' AND e.claim_token = $2 \
    RETURNING e.attempts, e.status = 'dead'";

#[tracing::instrument(target = "otel", skip_all)]
async fn retry_batch(
    pool: impl sqlx::PgExecutor<'_>,
    held: Held,
    err: &str,
    keep_batch: bool,
) -> sqlx::Result<Option<Retry>> {
    let delays: Vec<i64> = (0..MAX_ATTEMPTS - 1)
        .map(|attempts| match retry_after_failure(attempts) {
            Retry::After { secs, .. } => secs,
            Retry::Dead { .. } => 0,
        })
        .collect();
    let rows: Vec<(i32, bool)> = sqlx::query_as(RETRY_BATCH_SQL)
        .bind(held.batch_id)
        .bind(held.token)
        .bind(err)
        .bind(keep_batch)
        .bind(&delays)
        .bind(MAX_ATTEMPTS)
        .fetch_all(pool)
        .await?;
    let most = |dead: bool| rows.iter().filter(|r| r.1 == dead).map(|r| r.0).max();
    Ok(match (most(true), most(false)) {
        (Some(attempts), _) => Some(Retry::Dead { attempts }),
        (None, Some(attempts)) => {
            let secs = usize::try_from(attempts - 1).ok().and_then(|i| delays.get(i)).copied();
            Some(Retry::After { attempts, secs: secs.unwrap_or_default() })
        }
        (None, None) => None,
    })
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn reclaim_stranded(pool: &PgPool) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_events SET status = 'pending', claim_token = NULL \
         WHERE status = 'claimed' AND next_attempt_at < now()",
    )
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn cancel_expired(pool: &PgPool) -> sqlx::Result<u64> {
    sqlx::query(
        "UPDATE inbox_events SET status = 'cancelled', last_error = 'expired before delivery' \
         WHERE status = 'pending' AND expires_at <= now()",
    )
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}
