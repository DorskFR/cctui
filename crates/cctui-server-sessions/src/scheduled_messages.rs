//! Messages scheduled into a session, stored as inbox events on its
//! `session:<id>` lane. Each one is its own batch under its turn id.

use cctui_proto::api::auto_followup::SendFollowup;
use cctui_server_kernel::sessions_types::{Source, peer_message_sender};
use chrono::{DateTime, Duration, Utc};

use crate::context::SessionsContext;
use crate::error::AppError;
use crate::inbox::claim;
use crate::inbox::deliver::Outcome;
use crate::inbox::queued::{OWNER_GONE, acting_as};
use crate::inbox::store::{NewEvent, insert_event, session_lane, session_lane_owner};
use crate::outbox::{CLAIM_LEASE_SECS, Retry};
#[cfg(test)]
use crate::outbox::{MAX_ATTEMPTS, retry_after_failure};
use crate::store::sessions::SessionRowStatus;

pub const MAX_HORIZON_DAYS: i64 = 30;

#[derive(Debug, PartialEq, Eq)]
pub enum DeliverAtError {
    Malformed,
    Past,
    TooFar,
}

impl std::fmt::Display for DeliverAtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "deliver_at must be an RFC3339 timestamp",
            Self::Past => "deliver_at must be in the future",
            Self::TooFar => "deliver_at must be at most 30 days ahead",
        })
    }
}

pub fn parse_deliver_at(raw: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, DeliverAtError> {
    let at = DateTime::parse_from_rfc3339(raw.trim())
        .map_err(|_| DeliverAtError::Malformed)?
        .with_timezone(&Utc);
    if at <= now {
        return Err(DeliverAtError::Past);
    }
    if at > now + Duration::days(MAX_HORIZON_DAYS) {
        return Err(DeliverAtError::TooFar);
    }
    Ok(at)
}

/// Reason a message can never be delivered to a session in this status.
#[must_use]
pub fn undeliverable_reason(session_status: Option<&str>) -> Option<&'static str> {
    let Some(status) = session_status else {
        return Some("session no longer exists");
    };
    match SessionRowStatus::parse(status)? {
        SessionRowStatus::Ended => Some("session ended before delivery"),
        SessionRowStatus::Archived => Some("session archived before delivery"),
        SessionRowStatus::Failed => Some("session failed to launch"),
        _ => None,
    }
}

pub const SEAL_NEEDS_KEY: &str = "a message with <redacted> spans can only be scheduled when \
     the server has a vault key (CCTUI_VAULT_KEY)";
const UNSEALABLE: &str = "the sealed message could not be decrypted with the vault key";

/// The stored form of `content`: `<redacted>` spans masked in the shown body,
/// the real text kept only encrypted. `key` is read only when there is a span.
pub fn seal(
    content: &str,
    key: impl FnOnce() -> Vec<u8>,
) -> Result<(String, Option<String>), &'static str> {
    crate::routes::spawn::seal_redacted(content, key).map_err(|_| SEAL_NEEDS_KEY)
}

/// The text to deliver: the sealed original when there is one.
pub fn delivery_text(
    row: &ClaimedRow,
    key: impl FnOnce() -> Vec<u8>,
) -> Result<String, &'static str> {
    let Some(sealed) = &row.sealed_body else { return Ok(row.body.clone()) };
    let key = key();
    if key.is_empty() {
        return Err(UNSEALABLE);
    }
    crate::crypto::decrypt(sealed, &key).ok_or(UNSEALABLE)
}

pub const KIND: &str = "scheduled_message";
/// The `origin` of an answer to an item of the "needs you" list. It waits for
/// seconds only, so that it can be taken back, and reads as any other message.
pub const ANSWER: &str = "user_action";

#[derive(sqlx::FromRow)]
pub struct ClaimedRow {
    pub id: uuid::Uuid,
    pub session_id: String,
    pub body: String,
    pub sealed_body: Option<String>,
    pub ask_picks: Option<serde_json::Value>,
    pub attempts: i32,
    pub turn_id: uuid::Uuid,
    pub user_id: uuid::Uuid,
    pub deliver_at: DateTime<Utc>,
    pub session_status: Option<String>,
    pub session_tempo: Option<String>,
    pub claim_token: uuid::Uuid,
    pub origin: Option<String>,
}

impl ClaimedRow {
    #[must_use]
    pub const fn held(&self) -> claim::Held {
        claim::Held { batch_id: self.turn_id, token: self.claim_token }
    }
}

const CLAIMED_SQL: &str = "\
    SELECT e.id, substr(l.key, 9) AS session_id, e.body, e.sealed_body, \
           e.payload->'ask_picks' AS ask_picks, e.attempts, e.batch_id AS turn_id, e.user_id, \
           e.not_before AS deliver_at, s.status AS session_status, s.tempo AS session_tempo, \
           e.claim_token, e.payload->>'origin' AS origin \
    FROM inbox_events e \
    JOIN inbox_lanes l ON l.id = e.lane_id \
    LEFT JOIN sessions s ON s.id = l.session_id \
    WHERE e.batch_id = $1 AND e.status = 'claimed' AND e.payload->>'kind' = 'scheduled_message'";

const CLAIM_ONE_SQL: &str = "\
    WITH claimed AS ( \
        UPDATE inbox_events e \
        SET status = 'claimed', batch_id = COALESCE(e.batch_id, gen_random_uuid()), \
            claim_token = gen_random_uuid(), \
            next_attempt_at = now() + $3::bigint * interval '1 second' \
        FROM inbox_lanes l \
        WHERE l.id = e.lane_id AND e.id = $1 AND l.key = 'session:' || $2::text \
          AND e.status IN ('pending', 'dead') \
          AND e.payload->>'kind' = 'scheduled_message' \
        RETURNING e.id, l.session_id AS lane_session, e.body, e.sealed_body, e.payload, \
                  e.attempts, e.batch_id, e.user_id, e.not_before, e.claim_token) \
    SELECT c.id, $2::text AS session_id, c.body, c.sealed_body, \
           c.payload->'ask_picks' AS ask_picks, c.attempts, c.batch_id AS turn_id, c.user_id, \
           c.not_before AS deliver_at, s.status AS session_status, s.tempo AS session_tempo, \
           c.claim_token, c.payload->>'origin' AS origin \
    FROM claimed c LEFT JOIN sessions s ON s.id = c.lane_session";

/// The scheduled message a lane worker just claimed, when it is the whole batch.
pub async fn claimed(
    pool: &sqlx::PgPool,
    events: &[crate::inbox::claim::BatchEvent],
) -> sqlx::Result<Option<ClaimedRow>> {
    let [event] = events else { return Ok(None) };
    sqlx::query_as(CLAIMED_SQL).bind(event.batch_id).fetch_optional(pool).await
}

/// The user sends it now: also one that was given up on.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn claim_one(
    pool: &sqlx::PgPool,
    session_id: &str,
    id: uuid::Uuid,
) -> sqlx::Result<Option<ClaimedRow>> {
    sqlx::query_as(CLAIM_ONE_SQL)
        .bind(id)
        .bind(session_id)
        .bind(CLAIM_LEASE_SECS)
        .fetch_optional(pool)
        .await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn scheduled_turns(
    pool: &sqlx::PgPool,
    session_id: &str,
) -> sqlx::Result<std::collections::HashMap<uuid::Uuid, DateTime<Utc>>> {
    let rows: Vec<(uuid::Uuid, DateTime<Utc>)> =
        sqlx::query_as("SELECT turn_id, scheduled_at FROM scheduled_turns WHERE session_id = $1")
            .bind(session_id)
            .fetch_all(pool)
            .await?;
    Ok(rows.into_iter().collect())
}

/// The lane worker's delivery, with what the message's author may do now: one who
/// may not write to the session sends nothing, and a wake needs the right to
/// start a session.
pub async fn deliver_due<S: SessionsContext>(state: &S, row: ClaimedRow) -> Outcome {
    match authorize_author(state, &row).await {
        Ok(()) => deliver(state, row, None).await,
        Err(e) => {
            let (code, axum::Json(e)) = e.into_parts();
            if code.is_server_error() {
                Outcome::RetryKept(e.error)
            } else {
                tracing::warn!(event_id = %row.id, "scheduled message refused: {}", e.error);
                Outcome::Dead(e.error)
            }
        }
    }
}

const MAY_NOT_WRITE: &str = "its author may not write to this session any more";

async fn authorize_author<S: SessionsContext>(state: &S, row: &ClaimedRow) -> Result<(), AppError> {
    let Some(author) = acting_as(state.pool(), row.user_id).await? else {
        return Err(AppError::forbidden(OWNER_GONE));
    };
    let Some(status) = row.session_status.as_deref() else { return Ok(()) };
    if undeliverable_reason(Some(status)).is_some() {
        return Ok(());
    }
    crate::authz::authorize_session_write(&author, &row.session_id, state.pool())
        .await
        .map_err(|code| AppError::new(code, MAY_NOT_WRITE))?;
    if !crate::routes::sessions::reply_wakes_worker(status, row.session_tempo.as_deref()) {
        return Ok(());
    }
    crate::routes::spawn::authorize_session_launch(state, &author, &row.session_id).await
}

/// Failures keep the batch, so a retry still carries the scheduled turn id.
///
/// A follow-up starts under the rights of `caller`, who sends it now, else
/// under those of the message's author.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn deliver<S: SessionsContext>(
    state: &S,
    mut row: ClaimedRow,
    caller: Option<&crate::auth::AuthContext>,
) -> Outcome {
    let settled = match crate::schedule_tool::proposals::settle(state, &row).await {
        Ok(settled) => settled,
        Err(e) => return Outcome::RetryKept(e),
    };
    if let Some(reason) = undeliverable_reason(row.session_status.as_deref()) {
        return match settled.filter(|settled| settled.approved) {
            None => Outcome::Dead(reason.to_owned()),
            // It may be read yet, when the session's machine comes back.
            Some(settled) if settled.now => Outcome::Skip,
            Some(_) => Outcome::Delivered { session_id: row.session_id, delivered_as: "applied" },
        };
    }
    // A schedule approval can take effect without the daemon. Its message
    // stays queued until the destination can read it.
    if settled.as_ref().is_some_and(|settled| settled.now) {
        let connected = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND machine_uuid = ANY($2))",
        )
        .bind(&row.session_id)
        .bind(state.bus().connected_daemons())
        .fetch_one(state.pool())
        .await;
        match connected {
            Ok(true) => {}
            Ok(false) => return Outcome::Skip,
            Err(e) => return Outcome::RetryKept(e.to_string()),
        }
    }
    match crate::followup_op::in_progress(state.pool(), &row.session_id).await {
        Ok(false) => {}
        Ok(true) => return Outcome::Skip,
        Err(e) => return Outcome::RetryKept(e.to_string()),
    }
    let text = match delivery_text(&row, crate::crypto::vault_key) {
        Ok(text) => text,
        Err(reason) => return Outcome::Dead(reason.to_owned()),
    };
    let text = match settled {
        Some(settled) => format!("{text}\n\n{}", settled.text),
        None => text,
    };
    let ask_picks: Option<Vec<Vec<usize>>> =
        row.ask_picks.take().and_then(|v| serde_json::from_value(v).ok());
    let key = row.turn_id.to_string();
    match follow_up(state, caller, &row, &text, ask_picks.as_deref(), &key).await {
        Ok(None) => {}
        Ok(Some(followed)) => {
            return Outcome::Delivered {
                session_id: followed.to.unwrap_or(row.session_id),
                delivered_as: "followup",
            };
        }
        Err(e) => return Outcome::RetryKept(e.into_parts().1.0.error),
    }
    let reply = crate::inbox::verdict::Reply { text, ask_picks };
    let (command_id, dispatch) =
        crate::inbox::verdict::dispatch(state, &row.session_id, row.held(), reply).await;
    match dispatch {
        Ok(()) => {
            if row.origin.as_deref() != Some(ANSWER)
                && let Err(e) = record_turn(state.pool(), &row).await
            {
                tracing::warn!(event_id = %row.id, "scheduled turn not recorded: {e}");
            }
            Outcome::Sent { session_id: row.session_id, command_id }
        }
        Err(err) => Outcome::RetryKept(err.to_string()),
    }
}

/// The cache is judged now, at delivery: by the time a message scheduled
/// hours ago lands, the session it was typed into has usually gone cold.
#[tracing::instrument(target = "otel", skip_all)]
async fn follow_up<S: SessionsContext>(
    state: &S,
    caller: Option<&crate::auth::AuthContext>,
    row: &ClaimedRow,
    text: &str,
    ask_picks: Option<&[Vec<usize>]>,
    key: &str,
) -> Result<Option<crate::auto_followup::Followed>, AppError> {
    let msg = crate::auto_followup::cold::Message { text, ask_picks, key: Some(key) };
    let cold = crate::auto_followup::cold::route(state, caller, row.user_id, &row.session_id, msg);
    if let Some(followed) = cold.await? {
        return Ok(Some(followed));
    }
    let followup = if ask_picks.is_some() { SendFollowup::Never } else { SendFollowup::Auto };
    crate::auto_followup::route(state, caller, &row.session_id, followup, text, Some(key)).await
}

/// The suffix of a reason nobody can be sure about.
const MAY_START: &str = " (it may still start)";

/// What becomes of a scheduled message, or of any other inbox event, whose
/// follow-up failed.
///
/// Cancelled with it, it is never sent. Anything else leaves it to the user:
/// a launch nobody heard of may still come up, one the daemon gave up on after
/// its time as well, and two sessions would then do the same work. Clients
/// choose keys too, so the lane has to belong to the follow-up's owner. A preset
/// keys its follow-up by the bare batch.
const SETTLE_LOST_SQL: &str = "\
    UPDATE inbox_events e \
       SET status = CASE WHEN o.error = $1 THEN 'cancelled' ELSE 'dead' END, \
           last_error = CASE WHEN o.error <> $1 AND o.spawn_key IS NOT NULL \
                             THEN o.error || $2 ELSE o.error END, \
           attempts = e.attempts + 1, next_attempt_at = now(), claim_token = NULL, \
           delivered_at = NULL, delivered_session_id = NULL, delivered_as = NULL \
      FROM session_followup_ops o, inbox_lanes l \
     WHERE o.state = 'failed' AND o.settled_at > now() - interval '1 hour' \
       AND l.id = e.lane_id \
       AND (l.user_id = o.owner_id OR l.key = 'session:' || o.source_session_id \
            OR l.session_id = o.source_session_id) \
       AND o.idempotency_key IN ('auto:' || e.batch_id::text, e.batch_id::text) \
       AND e.status = 'delivered' AND e.delivered_as = 'followup' \
    RETURNING e.lane_id, e.status, e.last_error, \
              COALESCE(e.payload->>'kind' = 'scheduled_message', false)";

#[tracing::instrument(target = "otel", skip_all)]
pub async fn settle_lost<S: SessionsContext>(state: &S) -> sqlx::Result<()> {
    let mut settled: Vec<(uuid::Uuid, String, Option<String>, bool)> =
        sqlx::query_as(SETTLE_LOST_SQL)
            .bind(crate::followup_op::CANCELLED)
            .bind(MAY_START)
            .fetch_all(state.pool())
            .await?;
    // The events of one batch are one notice.
    settled.sort();
    settled.dedup();
    for (lane, status, error, scheduled) in settled {
        tracing::info!(%lane, %status, scheduled, "the follow-up of an inbox message failed");
        if status != "dead" {
            continue;
        }
        let reason = error.unwrap_or_default();
        if let Some(notice) =
            crate::inbox::guards::message_lost(state.pool(), lane, &reason, scheduled).await?
        {
            crate::inbox::guards::alert(state, notice);
        }
    }
    tell_senders(state).await
}

/// Failed follow-ups that a message of another session started. One that was
/// never launched is left out: its message went to the session itself.
const LOST_PEER_SQL: &str = "\
    SELECT o.id, o.source_session_id, o.owner_id, substr(o.idempotency_key, 6) AS message_key, \
           COALESCE(o.error, '') AS error \
      FROM session_followup_ops o \
     WHERE o.state = 'failed' AND o.settled_at > now() - interval '1 hour' \
       AND o.spawn_key IS NOT NULL AND o.owner_id IS NOT NULL \
       AND o.idempotency_key LIKE 'auto:peer:%'";

#[derive(sqlx::FromRow)]
struct LostPeer {
    id: uuid::Uuid,
    source_session_id: String,
    owner_id: uuid::Uuid,
    message_key: String,
    error: String,
}

/// The sender was told its message arrived. The follow-up's id keeps this to
/// one event, however often it runs.
#[tracing::instrument(target = "otel", skip_all)]
async fn tell_senders<S: SessionsContext>(state: &S) -> sqlx::Result<()> {
    let pool = state.pool();
    let lost: Vec<LostPeer> = sqlx::query_as(LOST_PEER_SQL).fetch_all(pool).await?;
    for op in lost {
        let Some(sender) = peer_message_sender(&op.message_key) else { continue };
        // Clients choose keys too: nobody writes into another user's session.
        if session_lane_owner(pool, sender).await?.flatten() != Some(op.owner_id) {
            continue;
        }
        let lane_id = session_lane(pool, op.owner_id, sender).await?;
        let source_id = op.id.to_string();
        let body = format!(
            "{}your message to session {} did not arrive: the follow-up it started failed: \
             {}{MAY_START}. That session is as it was. Do not simply send the message again: check first \
             that no follow-up came up, and tell the user if it keeps failing.",
            crate::cold_hold::UNDELIVERED,
            op.source_session_id,
            op.error
        );
        let event = NewEvent {
            lane_id,
            user_id: op.owner_id,
            source: Source::Approval,
            source_id: Some(&source_id),
            body: &body,
            payload: None,
            not_before: None,
            expires_at: None,
        };
        if !insert_event(pool, &event).await?.deduplicated {
            crate::inbox::deliver::wake_lane(state, lane_id);
        }
    }
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all)]
async fn record_turn(pool: &sqlx::PgPool, row: &ClaimedRow) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO scheduled_turns (turn_id, session_id, event_id, scheduled_at) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (turn_id) DO NOTHING",
    )
    .bind(row.turn_id)
    .bind(&row.session_id)
    .bind(row.id)
    .bind(row.deliver_at)
    .execute(pool)
    .await
    .map(|_| ())
}

/// Settle a send-now claim, which no lane worker holds.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn settle(
    pool: &sqlx::PgPool,
    held: claim::Held,
    outcome: Outcome,
) -> sqlx::Result<Result<(), String>> {
    let turn_id = held.batch_id;
    Ok(match outcome {
        Outcome::Delivered { session_id, delivered_as } => {
            claim::mark_delivered(pool, held, &session_id, delivered_as).await?;
            Ok(())
        }
        Outcome::Sent { session_id, command_id } => {
            match crate::inbox::verdict::settle_sent(pool, held, &session_id, command_id).await? {
                None => Ok(()),
                Some(_) => Err(crate::inbox::verdict::REFUSED.to_owned()),
            }
        }
        Outcome::Skip => {
            claim::defer(pool, held).await?;
            Ok(())
        }
        Outcome::Dead(reason) => {
            claim::mark_dead(pool, held, &reason).await?;
            Err(reason)
        }
        Outcome::Retry(err) | Outcome::RetryKept(err) => {
            if let Some(Retry::Dead { attempts }) =
                claim::record_ambiguous_failure(pool, held, &err).await?
            {
                tracing::error!(%turn_id, attempts, "scheduled message dead-lettered: {err}");
            }
            Err(err)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-09-24T10:00:00Z").unwrap().with_timezone(&Utc)
    }

    #[test]
    fn deliver_at_must_be_future_and_within_horizon() {
        assert_eq!(parse_deliver_at("nope", now()), Err(DeliverAtError::Malformed));
        assert_eq!(parse_deliver_at("2026-09-24T10:00:00Z", now()), Err(DeliverAtError::Past));
        assert_eq!(parse_deliver_at("2026-09-24T09:00:00Z", now()), Err(DeliverAtError::Past));
        assert_eq!(parse_deliver_at("2026-10-24T10:00:01Z", now()), Err(DeliverAtError::TooFar));
        assert_eq!(parse_deliver_at("2026-10-24T10:00:00Z", now()), Ok(now() + Duration::days(30)));
        assert_eq!(
            parse_deliver_at("2026-09-25T09:00:00+02:00", now()),
            Ok(now() + Duration::hours(21))
        );
    }

    /// Doubling 10 s → 1 h within the shared ±20% jitter, then dead-lettered once
    /// the attempt budget is spent.
    #[test]
    fn failures_back_off_then_dead_letter() {
        for (attempts, base) in [(0, 10), (1, 20), (2, 40), (6, 640)] {
            let (lo, hi) = (base * 8 / 10, base * 12 / 10);
            match retry_after_failure(attempts) {
                Retry::After { attempts: next, secs } => {
                    assert_eq!(next, attempts + 1);
                    assert!(
                        (lo..=hi).contains(&secs),
                        "attempts {attempts}: {secs}s outside {lo}..={hi}"
                    );
                }
                other @ Retry::Dead { .. } => {
                    panic!("attempts {attempts} should retry, got {other:?}")
                }
            }
        }
        assert_eq!(retry_after_failure(MAX_ATTEMPTS - 1), Retry::Dead { attempts: MAX_ATTEMPTS });
        assert_eq!(retry_after_failure(20), Retry::Dead { attempts: 21 });
    }

    /// Sum of the superseded fixed table (10/30/120/300/900/1800/3600). The
    /// doubling schedule must reach at least this far, even at the bottom of the
    /// jitter range, or an hour-long outage dead-letters where it used to recover.
    const PREVIOUS_HORIZON_SECS: i64 = 6760;

    #[test]
    fn retry_horizon_is_no_shorter_than_the_table_it_replaced() {
        let horizon: i64 = (0..MAX_ATTEMPTS - 1)
            .map(|attempts| match retry_after_failure(attempts) {
                Retry::After { secs, .. } => secs,
                Retry::Dead { .. } => panic!("attempts {attempts} is inside the budget"),
            })
            .sum();
        assert!(
            horizon >= PREVIOUS_HORIZON_SECS,
            "horizon {horizon}s is shorter than the {PREVIOUS_HORIZON_SECS}s it replaced"
        );
        assert!(horizon >= 3600, "horizon {horizon}s cannot outlast a one-hour outage");
        assert_eq!(retry_after_failure(MAX_ATTEMPTS - 1), Retry::Dead { attempts: MAX_ATTEMPTS });
    }

    #[test]
    fn ended_and_archived_sessions_are_undeliverable() {
        assert!(undeliverable_reason(Some("ended")).is_some());
        assert!(undeliverable_reason(Some("archived")).is_some());
        assert!(undeliverable_reason(Some("failed")).is_some());
        assert!(undeliverable_reason(None).is_some());
        assert_eq!(undeliverable_reason(Some("active")), None);
        assert_eq!(undeliverable_reason(Some("inactive")), None);
    }
}

#[cfg(test)]
mod reply_gate_tests {

    use crate::routes::sessions::reply_wakes_worker;

    #[test]
    fn only_a_gone_worker_or_a_stopped_session_is_woken() {
        assert!(reply_wakes_worker("inactive", Some("hibernated")));
        assert!(reply_wakes_worker("active", Some("dead")));
        assert!(reply_wakes_worker("ended", None));
        assert!(reply_wakes_worker("failed", None));
        assert!(reply_wakes_worker("archived", None));
        assert!(!reply_wakes_worker("active", Some("idle")));
        assert!(!reply_wakes_worker("inactive", Some("blocked")));
        assert!(!reply_wakes_worker("new", None));
        assert!(!reply_wakes_worker("draft", None));
    }
}
