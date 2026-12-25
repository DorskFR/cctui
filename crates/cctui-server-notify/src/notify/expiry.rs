use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::store::{Edge, NotificationRecord, awaits_decision, close_in, live_approval};
use cctui_server_kernel::sessions_types::{Source, session_lane_key};
use cctui_server_kernel::store::sessions::ANSWERS_TO_PARENT;

pub const DECISION_EVENT: &str = "notification.decision";
pub const SUBJECT_GONE: &str = "subject_gone";
const SWEEP_LIMIT: i64 = 100;

const LIVE_APPROVAL: &str = live_approval!();

pub async fn sweep(pool: &PgPool) {
    match expire_due(pool, None).await {
        Ok(0) => {}
        Ok(n) => tracing::debug!(expired = n, "notifications expired"),
        Err(e) => tracing::warn!("notification expiry sweep failed: {e}"),
    }
    match close_stale_approvals(pool, None).await {
        Ok(0) => {}
        Ok(n) => tracing::debug!(closed = n, "stale approvals closed"),
        Err(e) => tracing::warn!("stale approval sweep failed: {e}"),
    }
    match close_settled(pool, None).await {
        Ok(0) => {}
        Ok(n) => tracing::debug!(closed = n, "notices of settled troubles closed"),
        Err(e) => tracing::warn!("settled notice sweep failed: {e}"),
    }
}

/// A lane that was resumed, drained or has nothing undelivered left, and a stuck
/// session that worked on after the error its notice is anchored to.
const SETTLED_SQL: &str = "\
    SELECT n.id FROM notifications n \
    WHERE n.state IN ('pending', 'delivered', 'read') AND ($2::uuid IS NULL OR n.user_id = $2) \
      AND ((n.kind = 'inbox_stuck' AND n.subject_kind = 'inbox_lane' AND NOT EXISTS ( \
              SELECT 1 FROM inbox_lanes l WHERE l.id::text = n.subject_id \
                AND CASE split_part(n.collapse_key, ':', 1) \
                    WHEN 'inbox_ceiling' THEN l.paused \
                    WHEN 'inbox_stuck' THEN l.stuck_alerted_at IS NOT NULL \
                    WHEN 'inbox_dead' THEN EXISTS (SELECT 1 FROM inbox_events e \
                                       WHERE e.lane_id = l.id AND e.status = 'dead') \
                    ELSE true END)) \
        OR (n.kind = 'session_stuck' AND EXISTS ( \
              SELECT 1 FROM stream_events p WHERE p.session_id = n.session_id AND p.id > n.anchor_seq \
                AND (p.event_type = 'tool_use' OR (p.event_type = 'message' \
                     AND p.payload->>'role' = 'assistant' \
                     AND COALESCE(p.payload->>'text', '') <> '' \
                     AND p.payload->>'text' NOT LIKE 'API Error:%' \
                     AND p.payload->>'text' NOT LIKE 'Please run /login%' \
                     AND p.payload->>'text' NOT ILIKE '%automatically restarted%'))))) \
    ORDER BY n.created_at LIMIT $1";

/// Closes notices whose cause is gone: nobody has to look any more.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn close_settled(pool: &PgPool, user: Option<Uuid>) -> sqlx::Result<usize> {
    let settled: Vec<Uuid> =
        sqlx::query_scalar(SETTLED_SQL).bind(SWEEP_LIMIT).bind(user).fetch_all(pool).await?;
    Ok(close_each(pool, settled, SUBJECT_GONE).await)
}

async fn close_each(pool: &PgPool, ids: Vec<Uuid>, reason: &str) -> usize {
    let mut closed = 0;
    for id in ids {
        match close(pool, id, Edge::Resolve { reason }).await {
            Ok(true) => closed += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(notification_id = %id, "settled notice not closed: {e}"),
        }
    }
    closed
}

/// Approvals whose session ended, was archived or declared past them wait on
/// nothing, and what a child waits for is its living parent's to give.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn close_stale_approvals(pool: &PgPool, user: Option<Uuid>) -> sqlx::Result<usize> {
    let stale: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT n.id FROM notifications n \
         WHERE n.kind = 'approval' AND n.subject_kind IS DISTINCT FROM 'held_message' \
           AND n.state IN ('pending', 'delivered', 'read') \
           AND ($2::uuid IS NULL OR n.user_id = $2) \
           AND (NOT {LIVE_APPROVAL} OR EXISTS (SELECT 1 FROM sessions s \
                 WHERE s.id = n.session_id AND {ANSWERS_TO_PARENT})) \
         ORDER BY n.created_at LIMIT $1"
    )))
    .bind(SWEEP_LIMIT)
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(close_each(pool, stale, SUBJECT_GONE).await)
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn expire_due(pool: &PgPool, user: Option<Uuid>) -> sqlx::Result<usize> {
    let due: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM notifications \
         WHERE state IN ('pending', 'delivered', 'read') AND expires_at <= now() \
           AND ($2::uuid IS NULL OR user_id = $2) \
         ORDER BY expires_at LIMIT $1",
    )
    .bind(SWEEP_LIMIT)
    .bind(user)
    .fetch_all(pool)
    .await?;
    let mut expired = 0;
    for id in due {
        match close(pool, id, Edge::Expire).await {
            Ok(true) => expired += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(notification_id = %id, "notification expiry failed: {e}"),
        }
    }
    Ok(expired)
}

async fn close(pool: &PgPool, id: Uuid, edge: Edge<'_>) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let Some((n, _)) = close_in(&mut tx, id, edge).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    super::in_app::changed(pool, &n).await;
    Ok(true)
}

/// The lane written to, when an answered or expired notice holds a run of a session.
pub(super) async fn record_decision(
    conn: &mut PgConnection,
    n: &NotificationRecord,
) -> sqlx::Result<Option<Uuid>> {
    let Some(session_id) = n.session_id.as_deref() else { return Ok(None) };
    if super::store::about_held(n) || super::store::asked_from_archive(&mut *conn, n).await? {
        return Ok(None);
    }
    if !matches!(n.state.as_str(), "acted" | "expired") || !awaits_decision(&mut *conn, n).await? {
        return Ok(None);
    }
    insert_decision(conn, n, session_id).await.map(Some)
}

#[must_use]
pub fn decision_payload(n: &NotificationRecord, session_id: &str) -> Value {
    let subject = n.subject_kind.as_ref().map(|kind| json!({ "kind": kind, "id": n.subject_id }));
    json!({
        "kind": DECISION_EVENT,
        "notification_id": n.id,
        "session_id": session_id,
        "subject": subject,
        "decision": n.decision,
        "note": n.decision_note,
        "actor": {
            "channel": n.acted_channel.as_deref().unwrap_or("system"),
            "user_id": n.acted_by,
        },
        "decided_at": n.acted_at.or(n.resolved_at),
        "idempotency_key": n.id,
    })
}

fn decision_body(n: &NotificationRecord) -> String {
    let decision = n.decision.as_deref().unwrap_or("expired");
    format!("{decision}: {}", n.decision_note.as_deref().unwrap_or(&n.title))
}

async fn insert_decision(
    conn: &mut PgConnection,
    n: &NotificationRecord,
    session_id: &str,
) -> sqlx::Result<Uuid> {
    let lane: Uuid = sqlx::query_scalar(
        "INSERT INTO inbox_lanes (user_id, key, session_id) VALUES ($1, $2, $3) \
         ON CONFLICT (user_id, key) DO UPDATE \
         SET session_id = COALESCE(inbox_lanes.session_id, EXCLUDED.session_id) \
         RETURNING id",
    )
    .bind(n.user_id)
    .bind(session_lane_key(session_id))
    .bind(session_id)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO inbox_events \
           (lane_id, user_id, source, source_id, body, payload, parent_session_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (lane_id, source, source_id) DO NOTHING",
    )
    .bind(lane)
    .bind(n.user_id)
    .bind(Source::Approval.as_str())
    .bind(n.id.to_string())
    .bind(decision_body(n))
    .bind(decision_payload(n, session_id))
    .bind(session_id)
    .execute(conn)
    .await?;
    Ok(lane)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use uuid::Uuid;

    use super::{close_settled, close_stale_approvals, expire_due};
    use cctui_server_kernel::test_support::seed_session;

    async fn db(name: &str) -> Option<PgPool> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        Some(pool)
    }

    async fn notice(
        pool: &PgPool,
        user: Uuid,
        session: &str,
        kind: &str,
        state: &str,
        actions: Value,
        expires_in_secs: i32,
    ) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO notifications (user_id, kind, session_id, subject_kind, subject_id, \
               title, actions, state, expires_at) \
             VALUES ($1, $6, $2, 'outcome', 'o-1', 'Ship it?', $3, $4, \
               now() + make_interval(secs => $5)) \
             RETURNING id",
        )
        .bind(user)
        .bind(session)
        .bind(actions)
        .bind(state)
        .bind(f64::from(expires_in_secs))
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn approve_reject() -> Value {
        json!([{ "id": "approve", "label": "Approve" }, { "id": "reject", "label": "Reject" }])
    }

    async fn state(pool: &PgPool, id: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT state, decision FROM notifications WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn decision_events(pool: &PgPool, id: Uuid) -> Vec<(String, String, Value, String)> {
        sqlx::query_as(
            "SELECT e.source, e.body, e.payload, l.key FROM inbox_events e \
             JOIN inbox_lanes l ON l.id = e.lane_id WHERE e.source_id = $1",
        )
        .bind(id.to_string())
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_expired_approval_moves_and_writes_exactly_one_decision_event() {
        let Some(pool) = db("notify_expiry_approval").await else { return };
        let (u, sid) = seed_session(&pool, "expiry-approval").await;
        let id = notice(&pool, u, &sid, "approval", "delivered", approve_reject(), -60).await;
        let delivery: Uuid = sqlx::query_scalar(
            "INSERT INTO notification_deliveries (notification_id, channel, state, provider_ref) \
             VALUES ($1, 'ntfy', 'sent', '{\"sequence_id\": \"s\"}') RETURNING id",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(expire_due(&pool, Some(u)).await.unwrap(), 1);
        assert_eq!(state(&pool, id).await, ("expired".into(), Some("expired".into())));
        let op: Option<String> =
            sqlx::query_scalar("SELECT op FROM notification_deliveries WHERE id = $1")
                .bind(delivery)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(op.as_deref(), Some("retract"), "the sent push is cleared");

        let events = decision_events(&pool, id).await;
        assert_eq!(events.len(), 1);
        let (source, body, payload, lane) = &events[0];
        assert_eq!((source.as_str(), body.as_str()), ("approval", "expired: Ship it?"));
        assert_eq!(lane, &format!("session:{sid}"));
        assert_eq!(payload["kind"], "notification.decision");
        assert_eq!(payload["decision"], "expired");
        assert_eq!(payload["session_id"], sid.as_str());
        assert_eq!(payload["subject"], json!({ "kind": "outcome", "id": "o-1" }));
        assert_eq!(payload["actor"]["channel"], "system");
        assert_eq!(payload["idempotency_key"], id.to_string());

        assert_eq!(expire_due(&pool, Some(u)).await.unwrap(), 0, "already expired");
        sqlx::query("UPDATE notifications SET state = 'read' WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(expire_due(&pool, Some(u)).await.unwrap(), 1);
        assert_eq!(decision_events(&pool, id).await.len(), 1, "no second decision event");
    }

    #[tokio::test]
    async fn only_open_past_due_notices_expire_and_info_ones_write_no_event() {
        let Some(pool) = db("notify_expiry_info").await else { return };
        let (u, sid) = seed_session(&pool, "expiry-info").await;
        let info = notice(&pool, u, &sid, "outcome_result", "pending", json!([]), -60).await;
        let fresh = notice(&pool, u, &sid, "approval", "pending", approve_reject(), 3600).await;
        let acted = notice(&pool, u, &sid, "approval", "acted", approve_reject(), -60).await;

        assert_eq!(expire_due(&pool, Some(u)).await.unwrap(), 1);
        assert_eq!(state(&pool, info).await.0, "expired");
        assert!(decision_events(&pool, info).await.is_empty());
        assert_eq!(state(&pool, fresh).await.0, "pending");
        assert_eq!(state(&pool, acted).await.0, "acted");
        assert!(decision_events(&pool, acted).await.is_empty());
    }

    #[tokio::test]
    async fn an_expired_approval_is_published_and_writes_one_event() {
        use cctui_proto::ws::ServerEvent;
        let Some(pool) = db("notify_expiry_publish").await else { return };
        let mut rx = crate::notify::in_app::test_bus().subscribe_server();
        let (u, sid) = seed_session(&pool, "expiry-publish").await;
        let id = notice(&pool, u, &sid, "approval", "pending", approve_reject(), -60).await;

        assert_eq!(expire_due(&pool, Some(u)).await.unwrap(), 1);
        let mut published = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let ServerEvent::Notification { notification } = &*frame.event
                && notification.id == id
            {
                published.push(notification.state.clone());
            }
        }
        assert_eq!(published, ["expired"]);
        assert_eq!(decision_events(&pool, id).await.len(), 1);
    }

    async fn set_status(pool: &PgPool, session: &str, status: &str) {
        sqlx::query("UPDATE sessions SET status = $2 WHERE id = $1")
            .bind(session)
            .bind(status)
            .execute(pool)
            .await
            .unwrap();
    }

    async fn resolved_reason(pool: &PgPool, id: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT state, resolved_reason FROM notifications WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_old_notice_of_a_child_that_asks_its_parent_is_closed() {
        let Some(pool) = db("notify_child_approvals").await else { return };
        let (u, parent) = seed_session(&pool, "child-parent").await;
        let (_, child) = seed_session(&pool, "child-asks").await;
        sqlx::query("UPDATE sessions SET parent_id = $2 WHERE id = $1")
            .bind(&child)
            .bind(&parent)
            .execute(&pool)
            .await
            .unwrap();
        let mut ids = Vec::new();
        for sid in [&parent, &child] {
            ids.push(notice(&pool, u, sid, "approval", "read", approve_reject(), 3600).await);
        }
        assert_eq!(close_stale_approvals(&pool, Some(u)).await.unwrap(), 1);
        assert_eq!(resolved_reason(&pool, ids[0]).await, ("read".into(), None));
        assert_eq!(resolved_reason(&pool, ids[1]).await.0, "resolved");
    }

    #[tokio::test]
    async fn ending_archiving_or_moving_past_a_session_closes_its_open_approval() {
        let Some(pool) = db("notify_stale_approvals").await else { return };
        let (u, ended) = seed_session(&pool, "stale-ended").await;
        let (_, archived) = seed_session(&pool, "stale-archived").await;
        let (_, moved) = seed_session(&pool, "stale-moved").await;
        let (_, live) = seed_session(&pool, "stale-live").await;
        let mut ids = Vec::new();
        for sid in [&ended, &archived, &moved, &live] {
            ids.push(notice(&pool, u, sid, "approval", "delivered", approve_reject(), 3600).await);
        }
        assert_eq!(close_stale_approvals(&pool, Some(u)).await.unwrap(), 0, "all live");

        set_status(&pool, &ended, "ended").await;
        set_status(&pool, &archived, "archived").await;
        sqlx::query(
            "INSERT INTO session_outcomes (session_id, status, headline, source) \
             VALUES ($1, 'result', 'done', 'tool')",
        )
        .bind(&moved)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(close_stale_approvals(&pool, Some(u)).await.unwrap(), 3);
        for &id in &ids[..3] {
            assert_eq!(
                resolved_reason(&pool, id).await,
                ("resolved".into(), Some("subject_gone".into()))
            );
            assert!(decision_events(&pool, id).await.is_empty(), "nobody is waiting");
        }
        assert_eq!(resolved_reason(&pool, ids[3]).await, ("delivered".into(), None));
    }

    async fn trouble(pool: &PgPool, user: Uuid, session: &str, kind: &str, about: &str) -> Uuid {
        let (subject, key) = match kind {
            "inbox_stuck" => (Some("inbox_lane"), about.to_owned()),
            _ => (None, format!("stuck:{session}")),
        };
        sqlx::query_scalar(
            "INSERT INTO notifications (user_id, kind, session_id, subject_kind, subject_id, \
               collapse_key, title, anchor_seq, expires_at) \
             VALUES ($1, $2, $3, $4, split_part($5, ':', 2), $5, 'Look here', \
               COALESCE((SELECT max(id) FROM stream_events), 0), now() + interval '1 day') \
             RETURNING id",
        )
        .bind(user)
        .bind(kind)
        .bind(session)
        .bind(subject)
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn run(pool: &PgPool, sql: &'static str, id: Uuid) {
        sqlx::query(sql).bind(id).execute(pool).await.unwrap();
    }

    #[tokio::test]
    async fn a_lane_notice_goes_once_the_lane_is_resumed_drained_or_retried() {
        let Some(pool) = db("notify_settled_lane").await else { return };
        let (u, sid) = seed_session(&pool, "settled-lane").await;
        let lane: Uuid = sqlx::query_scalar(
            "INSERT INTO inbox_lanes (user_id, key, session_id, paused, stuck_alerted_at) \
             VALUES ($1, 'ops', $2, true, now()) RETURNING id",
        )
        .bind(u)
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
        run(
            &pool,
            "INSERT INTO inbox_events (lane_id, user_id, source, body, status) \
             SELECT id, user_id, 'webhook', 'x', 'dead' FROM inbox_lanes WHERE id = $1",
            lane,
        )
        .await;
        let mut ids = Vec::new();
        for about in ["inbox_ceiling", "inbox_stuck", "inbox_dead"] {
            ids.push(trouble(&pool, u, &sid, "inbox_stuck", &format!("{about}:{lane}")).await);
        }
        assert_eq!(close_settled(&pool, Some(u)).await.unwrap(), 0, "all still true");
        for (id, cure) in ids.into_iter().zip([
            "UPDATE inbox_lanes SET paused = false WHERE id = $1",
            "UPDATE inbox_lanes SET stuck_alerted_at = NULL WHERE id = $1",
            "UPDATE inbox_events SET status = 'pending' WHERE lane_id = $1",
        ]) {
            run(&pool, cure, lane).await;
            assert_eq!(close_settled(&pool, Some(u)).await.unwrap(), 1, "{cure}");
            assert_eq!(resolved_reason(&pool, id).await.1.as_deref(), Some("subject_gone"));
        }
    }

    #[tokio::test]
    async fn a_stuck_session_that_works_on_takes_its_notice_along() {
        let Some(pool) = db("notify_settled_stuck").await else { return };
        let (u, sid) = seed_session(&pool, "settled-stuck").await;
        let id = trouble(&pool, u, &sid, "session_stuck", "").await;
        let say = async |role: &str, text: &str| {
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', $2)",
            )
            .bind(&sid)
            .bind(json!({ "role": role, "text": text }))
            .execute(&pool)
            .await
            .unwrap();
        };
        say("user", "go on").await;
        say("assistant", "API Error: the connection lost again").await;
        assert_eq!(close_settled(&pool, Some(u)).await.unwrap(), 0, "still stuck");
        say("assistant", "Back at it.").await;
        assert_eq!(close_settled(&pool, Some(u)).await.unwrap(), 1);
        assert_eq!(resolved_reason(&pool, id).await.0, "resolved");
    }

    #[tokio::test]
    async fn an_expired_info_notice_with_actions_writes_no_event() {
        let Some(pool) = db("notify_expiry_info_actions").await else { return };
        let (u, sid) = seed_session(&pool, "expiry-info-actions").await;
        let id = notice(&pool, u, &sid, "outcome_result", "pending", approve_reject(), -60).await;
        assert_eq!(expire_due(&pool, Some(u)).await.unwrap(), 1);
        assert!(decision_events(&pool, id).await.is_empty(), "only notices that hold a run");
    }
}
