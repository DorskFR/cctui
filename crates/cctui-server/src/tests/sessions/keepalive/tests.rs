use chrono::Utc;

use super::tick_prompt;

fn state_with(features: cctui_proto::features::FeatureSet) -> crate::state::AppState {
    let pool = sqlx::PgPool::connect_lazy("postgres://invalid").unwrap();
    let mut state = crate::state::AppState::for_test(pool);
    state.config.features = features;
    state
}

fn tick_payload() -> serde_json::Value {
    serde_json::json!({ "role": "user", "text": tick_prompt(Utc::now()) })
}

#[tokio::test]
async fn automation_on_observes_ingested_ticks() {
    let state = state_with(cctui_proto::features::FeatureSet::all());
    let mut payload = tick_payload();
    super::observe_message(&state, "s1", &mut payload).await;
    assert_eq!(payload["metadata"]["keepalive"], true);
}

#[tokio::test]
async fn automation_off_leaves_ingested_messages_untouched() {
    use cctui_proto::features::{Feature, FeatureSet};
    let state = state_with(FeatureSet::all().without(Feature::Automation));
    let mut tick = tick_payload();
    let before = tick.clone();
    super::observe_message(&state, "s1", &mut tick).await;
    assert_eq!(tick, before);
    let mut human = serde_json::json!({ "role": "user", "text": "hello" });
    super::observe_message(&state, "s1", &mut human).await;
    assert_eq!(human, serde_json::json!({ "role": "user", "text": "hello" }));
}

async fn state(name: &str) -> Option<crate::state::AppState> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    Some(crate::state::AppState::for_test(pool))
}

/// A Codex session sends its history again after a daemon restart.
#[tokio::test]
async fn an_old_message_sent_again_gives_no_new_tick_budget() {
    let Some(state) = state("keepalive_history_again").await else { return };
    let (user, id) =
        cctui_server_kernel::test_support::seed_session(&state.pool, "history-again").await;
    let item = |text: &str| serde_json::json!({ "type": "userMessage", "content": [{ "type": "text", "text": text }] });
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload, turn_id) \
         VALUES ($1, 'message', $2, gen_random_uuid())",
    )
    .bind(&id)
    .bind(item("go on"))
    .execute(&state.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE sessions SET keepalive_json = \
           '{\"interval_secs\": 240, \"max_ticks\": 5, \"ticks_sent\": 5, \"until\": null}' \
         WHERE id = $1",
    )
    .bind(&id)
    .execute(&state.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO session_timers (session_id, timer_ticks) VALUES ($1, 3)")
        .bind(&id)
        .execute(&state.pool)
        .await
        .unwrap();
    for (text, left) in [("go on", (5, 3)), ("and now this", (0, 0))] {
        super::observe_message(&state, &id, &mut item(text)).await;
        let sent: (i32, i32) = sqlx::query_as(
            "SELECT (s.keepalive_json->>'ticks_sent')::int, t.timer_ticks \
             FROM sessions s JOIN session_timers t ON t.session_id = s.id WHERE s.id = $1",
        )
        .bind(&id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
        assert_eq!(sent, left, "{text}");
    }
    sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&id).execute(&state.pool).await.ok();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(user).execute(&state.pool).await.ok();
}

/// A session with a timer that is due, and that timer.
async fn due(pool: &sqlx::PgPool, name: &str) -> (uuid::Uuid, super::DueTimer) {
    let (user, id) = cctui_server_kernel::test_support::seed_session(pool, name).await;
    sqlx::query(
        "INSERT INTO session_timers (session_id, timer_at, timer_prompt) \
         VALUES ($1, now() - interval '1 second', 'look again')",
    )
    .bind(&id)
    .execute(pool)
    .await
    .unwrap();
    (user, read(pool, &id).await)
}

async fn read(pool: &sqlx::PgPool, id: &str) -> super::DueTimer {
    sqlx::query_as(
        "SELECT s.id, s.status, s.tempo, s.soft_limit_reason, s.ended_at, \
                t.timer_prompt AS prompt, t.timer_at AS due_at, t.timer_ticks, \
                CASE WHEN t.put_off_to = t.timer_at THEN t.first_due_at END AS first_due_at \
         FROM sessions s JOIN session_timers t ON t.session_id = s.id WHERE s.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn stored(pool: &sqlx::PgPool, id: &str) -> (Option<String>, Option<bool>, i32) {
    sqlx::query_as(
        "SELECT timer_prompt, timer_at BETWEEN now() AND now() + interval '1 minute', timer_ticks \
         FROM session_timers WHERE session_id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn connect(
    state: &crate::state::AppState,
    id: &str,
) -> tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown> {
    let machine: uuid::Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(&state.pool)
        .await
        .unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);
    rx
}

/// The ids of the replies the daemon was given.
fn replies(
    rx: &mut tokio::sync::mpsc::Receiver<cctui_proto::ws::DaemonFrameDown>,
) -> Vec<Option<uuid::Uuid>> {
    use cctui_proto::adapter::AdapterCommand;
    let mut ids = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        if let cctui_proto::ws::DaemonFrameDown::Command { command, .. } = frame
            && let AdapterCommand::Reply { command_id, .. } = *command
        {
            ids.push(command_id);
        }
    }
    ids
}

async fn cleanup(pool: &sqlx::PgPool, user: uuid::Uuid, id: &str) {
    sqlx::query("DELETE FROM sessions WHERE id = $1").bind(id).execute(pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(user).execute(pool).await.unwrap();
}

#[tokio::test]
async fn a_timer_due_while_the_daemon_is_away_stays_set() {
    let Some(state) = state("keepalive_timer_away").await else { return };
    let (user, timer) = due(&state.pool, "keepalive-timer-away").await;

    super::send_timer(&state, &timer).await;

    let (prompt, soon, ticks) = stored(&state.pool, &timer.id).await;
    assert_eq!((prompt.as_deref(), soon, ticks), (Some("look again"), Some(true), 0));
    cleanup(&state.pool, user, &timer.id).await;
}

/// The daemon may have got the wake that seemed to fail; under the same id it
/// gives it to the agent only once.
#[tokio::test]
async fn a_wake_that_is_put_off_keeps_its_id_and_a_new_timer_gets_its_own() {
    let Some(state) = state("keepalive_timer_put_off").await else { return };
    let pool = &state.pool;
    let (user, timer) = due(pool, "keepalive-put-off").await;
    let wake = timer.wake_id();
    for _ in 0..2 {
        super::send_timer(&state, &read(pool, &timer.id).await).await;
    }
    let put_off = read(pool, &timer.id).await;
    assert_ne!(put_off.due_at, timer.due_at, "no daemon took it");
    let mut rx = connect(&state, &timer.id).await;
    super::send_timer(&state, &put_off).await;
    assert_eq!(replies(&mut rx), [Some(wake)]);

    sqlx::query(
        "UPDATE session_timers SET timer_at = now(), timer_prompt = 'again' WHERE session_id = $1",
    )
    .bind(&timer.id)
    .execute(pool)
    .await
    .unwrap();
    assert_ne!(read(pool, &timer.id).await.wake_id(), wake);
    cleanup(pool, user, &timer.id).await;
}

/// Sends `timer` into a connection nobody reads, two minutes before now.
async fn sent_unheard(state: &crate::state::AppState, timer: &super::DueTimer, ledger: bool) {
    // Gone with its connection by the time the machine is back.
    let before = crate::state::AppState::for_test(state.pool.clone());
    let mut rx = connect(&before, &timer.id).await;
    super::send_timer(&before, timer).await;
    assert_eq!(replies(&mut rx), [Some(timer.wake_id())]);
    for sql in [
        "UPDATE dispatched_turns SET claimed_at = now() - interval '3 minutes' WHERE session_id = $1",
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'daemon_lost' \
         WHERE id = $1",
    ] {
        sqlx::query(sql).bind(&timer.id).execute(&state.pool).await.unwrap();
    }
    sqlx::query(
        "UPDATE machines SET session_purge = $2 \
         WHERE id = (SELECT machine_uuid FROM sessions WHERE id = $1)",
    )
    .bind(&timer.id)
    .bind(ledger.then_some(true))
    .execute(&state.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_wake_lost_with_its_connection_goes_out_again_under_its_id() {
    let Some(state) = state("keepalive_timer_lost").await else { return };
    let pool = &state.pool;
    let (user, timer) = due(pool, "keepalive-lost").await;
    let wake = timer.wake_id();
    sent_unheard(&state, &timer, true).await;
    assert_eq!(stored(pool, &timer.id).await, (None, None, 1));

    super::rearm_lost(pool).await.unwrap();
    let again = read(pool, &timer.id).await;
    assert_eq!(
        (again.prompt.as_str(), again.wake_id(), again.timer_ticks),
        ("look again", wake, 0)
    );

    // The machine is back.
    sqlx::query(
        "UPDATE sessions SET status = 'active', ended_at = NULL, end_reason = NULL WHERE id = $1",
    )
    .bind(&timer.id)
    .execute(pool)
    .await
    .unwrap();
    let mut rx = connect(&state, &timer.id).await;
    super::send_timer(&state, &read(pool, &timer.id).await).await;
    assert_eq!(replies(&mut rx), [Some(wake)]);
    cleanup(pool, user, &timer.id).await;
}

#[tokio::test]
async fn a_wake_that_arrived_or_whose_daemon_keeps_no_ledger_is_not_sent_again() {
    let Some(state) = state("keepalive_timer_arrived").await else { return };
    let pool = &state.pool;
    for case in ["confirmed", "in the transcript", "no ledger"] {
        let (user, timer) = due(pool, "keepalive-arrived").await;
        sent_unheard(&state, &timer, case != "no ledger").await;
        if case == "confirmed" {
            let machine: uuid::Uuid =
                sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
                    .bind(&timer.id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            super::wake_arrived(pool, machine, timer.wake_id()).await.unwrap();
        }
        if case == "in the transcript" {
            let mut payload = tick_payload();
            super::observe_message(&state, &timer.id, &mut payload).await;
            sqlx::query(
                "INSERT INTO stream_events (session_id, event_type, payload) \
                 VALUES ($1, 'message', $2)",
            )
            .bind(&timer.id)
            .bind(payload)
            .execute(pool)
            .await
            .unwrap();
        }
        super::rearm_lost(pool).await.unwrap();
        assert_eq!(stored(pool, &timer.id).await, (None, None, 1), "{case}");
        cleanup(pool, user, &timer.id).await;
    }
}

#[tokio::test]
async fn a_wake_the_daemon_refuses_is_set_again() {
    let Some(state) = state("keepalive_timer_refused").await else { return };
    let pool = &state.pool;
    let (user, timer) = due(pool, "keepalive-refused").await;
    let mut rx = connect(&state, &timer.id).await;
    let machine: uuid::Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(&timer.id)
        .fetch_one(pool)
        .await
        .unwrap();
    super::send_timer(&state, &timer).await;
    assert_eq!(replies(&mut rx), [Some(timer.wake_id())]);
    assert_eq!(stored(pool, &timer.id).await, (None, None, 1));

    let refused = async |machine| {
        cctui_server_sessions::keepalive::wake_refused(pool, machine, timer.wake_id())
            .await
            .unwrap()
    };
    assert!(!refused(uuid::Uuid::new_v4()).await, "another machine has no say in it");
    assert!(refused(machine).await);
    let (prompt, soon, ticks) = stored(pool, &timer.id).await;
    assert_eq!((prompt.as_deref(), soon, ticks), (Some("look again"), Some(true), 0));
    assert!(!refused(machine).await, "once");
    cleanup(pool, user, &timer.id).await;
}

async fn machine_of(pool: &sqlx::PgPool, id: &str) -> uuid::Uuid {
    sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_wake_refused_again_and_again_ends_with_a_line_in_the_session() {
    use cctui_server_sessions::keepalive::{MAX_REFUSALS, wake_refused};
    let Some(state) = state("keepalive_timer_given_up").await else { return };
    let pool = &state.pool;
    let (user, timer) = due(pool, "keepalive-given-up").await;
    let machine = machine_of(pool, &timer.id).await;
    let mut rx = connect(&state, &timer.id).await;
    let lines = async || -> Vec<String> {
        sqlx::query_scalar(
            "SELECT payload->>'text' FROM stream_events \
             WHERE session_id = $1 AND payload->>'role' = 'system_marker'",
        )
        .bind(&timer.id)
        .fetch_all(pool)
        .await
        .unwrap()
    };
    for _ in 0..MAX_REFUSALS {
        assert!(lines().await.is_empty());
        let next = read(pool, &timer.id).await;
        super::send_timer(&state, &next).await;
        assert_eq!(replies(&mut rx), [Some(next.wake_id())]);
        assert!(wake_refused(pool, machine, next.wake_id()).await.unwrap());
    }
    assert_eq!(stored(pool, &timer.id).await, (None, None, 0), "none of its own wakes is gone");
    let lines = lines().await;
    assert!(matches!(lines.as_slice(), [line] if line.contains("look again")), "{lines:?}");
    cleanup(pool, user, &timer.id).await;
}

#[tokio::test]
async fn a_refused_wake_does_not_wait_in_an_archived_session() {
    use cctui_server_sessions::keepalive::wake_refused;
    let Some(state) = state("keepalive_timer_refused_archived").await else { return };
    let pool = &state.pool;
    let (user, timer) = due(pool, "keepalive-refused-archived").await;
    let machine = machine_of(pool, &timer.id).await;
    let _rx = connect(&state, &timer.id).await;
    super::send_timer(&state, &timer).await;
    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&timer.id)
        .execute(pool)
        .await
        .unwrap();
    assert!(!wake_refused(pool, machine, timer.wake_id()).await.unwrap());
    let (prompt, _, _) = stored(pool, &timer.id).await;
    assert_eq!(prompt, None, "nothing fires when somebody opens it again");
    cleanup(pool, user, &timer.id).await;
}

#[tokio::test]
async fn a_wake_two_servers_look_at_is_sent_once() {
    let Some(state) = state("keepalive_timer_once").await else { return };
    let (user, timer) = due(&state.pool, "keepalive-timer-once").await;
    let mut rx = connect(&state, &timer.id).await;

    super::send_timer(&state, &timer).await;
    super::send_timer(&state, &timer).await;

    assert_eq!(replies(&mut rx).len(), 1);
    assert_eq!(stored(&state.pool, &timer.id).await, (None, None, 1), "one wake, counted once");
    cleanup(&state.pool, user, &timer.id).await;
}

/// The server died after it had taken the wake; whether the daemon got it is
/// not known. The daemon gives a reply it has had to the agent only once.
#[tokio::test]
async fn a_wake_its_server_did_not_live_to_settle_goes_out_again_under_the_same_id() {
    use cctui_server_sessions::turn_dedupe;
    let Some(state) = state("keepalive_timer_crash").await else { return };
    let pool = &state.pool;
    let (user, timer) = due(pool, "keepalive-timer-crash").await;
    let mut rx = connect(&state, &timer.id).await;
    let what = format!("timer:{}", timer.due_at.timestamp_micros());
    let wake = turn_dedupe::repeatable_id(&timer.id, &what);
    let claimed = turn_dedupe::claim(pool, &timer.id, wake).await.unwrap();
    assert!(matches!(claimed, turn_dedupe::Claim::Granted { .. }));

    super::send_timer(&state, &timer).await;
    assert!(replies(&mut rx).is_empty(), "the other server may still be at it");
    assert_eq!(read(pool, &timer.id).await.prompt, "look again", "nothing is lost");

    sqlx::query(
        "UPDATE dispatched_turns SET claimed_at = now() - interval '1 minute' \
         WHERE session_id = $1",
    )
    .bind(&timer.id)
    .execute(pool)
    .await
    .unwrap();
    super::send_timer(&state, &timer).await;
    assert_eq!(replies(&mut rx), [Some(wake)]);
    assert_eq!(stored(pool, &timer.id).await, (None, None, 1));
    cleanup(pool, user, &timer.id).await;
}

#[tokio::test]
async fn a_wake_waits_for_the_follow_up_that_replaces_its_session() {
    let Some(state) = state("keepalive_timer_replaced").await else { return };
    let (user, timer) = due(&state.pool, "keepalive-replaced").await;
    sqlx::query(
        "INSERT INTO session_followup_ops (source_session_id, owner_id, idempotency_key, reason, \
             instruction, archive_source, command_id) \
         VALUES ($1, $2, 'k', 'auto', 'go on', true, gen_random_uuid())",
    )
    .bind(&timer.id)
    .bind(user)
    .execute(&state.pool)
    .await
    .unwrap();
    let mut rx = connect(&state, &timer.id).await;

    super::send_timer(&state, &timer).await;

    assert!(rx.try_recv().is_err(), "the session is archived in a moment");
    let (prompt, _, _) = stored(&state.pool, &timer.id).await;
    assert_eq!(prompt.as_deref(), Some("look again"), "it goes along to the follow-up");
    cleanup(&state.pool, user, &timer.id).await;
}
