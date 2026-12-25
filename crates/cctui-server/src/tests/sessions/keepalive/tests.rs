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
                t.timer_prompt AS prompt, t.timer_at AS due_at, t.timer_ticks \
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
