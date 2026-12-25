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

#[tokio::test]
async fn a_timer_due_while_the_daemon_is_away_stays_set() {
    let Some(url) = cctui_server_kernel::test_support::db_url("keepalive_timer_away") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let owner =
        cctui_server_sessions::presets::test_support::seed_owner(&pool, "keepalive_timer").await;
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
         adapter_id) VALUES ($1, $2::uuid::text, $2, $3, '/w', 'active', 'claude-code')",
    )
    .bind(&id)
    .bind(owner.machine)
    .bind(owner.user)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO session_timers (session_id, timer_ticks) VALUES ($1, 1)")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let claimed: super::ClaimedTimer = sqlx::query_as(
        "SELECT id, status, tempo, agent_state, soft_limit_reason, ended_at, \
                'look again' AS prompt, 1 AS timer_ticks FROM sessions WHERE id = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();

    super::send_timer(&crate::state::AppState::for_test(pool.clone()), &claimed).await;

    let (prompt, soon, ticks): (Option<String>, Option<bool>, i32) = sqlx::query_as(
        "SELECT timer_prompt, timer_at BETWEEN now() AND now() + interval '1 minute', timer_ticks \
         FROM session_timers WHERE session_id = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((prompt.as_deref(), soon, ticks), (Some("look again"), Some(true), 0));
    sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&id).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(owner.user).execute(&pool).await.unwrap();
}

#[tokio::test]
async fn a_wake_waits_for_the_follow_up_that_replaces_its_session() {
    let Some(url) = cctui_server_kernel::test_support::db_url("keepalive_timer_replaced") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let (uid, id) =
        cctui_server_kernel::test_support::seed_session(&pool, "keepalive-replaced").await;
    let machine: uuid::Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO session_timers (session_id, timer_ticks) VALUES ($1, 1)")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_followup_ops (source_session_id, owner_id, idempotency_key, reason, \
             instruction, archive_source, command_id) \
         VALUES ($1, $2, 'k', 'auto', 'go on', true, gen_random_uuid())",
    )
    .bind(&id)
    .bind(uid)
    .execute(&pool)
    .await
    .unwrap();
    let claimed: super::ClaimedTimer = sqlx::query_as(
        "SELECT id, status, tempo, soft_limit_reason, ended_at, 'look again' AS prompt, \
                1 AS timer_ticks FROM sessions WHERE id = $1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let state = crate::state::AppState::for_test(pool.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);

    super::send_timer(&state, &claimed).await;

    assert!(rx.try_recv().is_err(), "the session is archived in a moment");
    let prompt: Option<String> =
        sqlx::query_scalar("SELECT timer_prompt FROM session_timers WHERE session_id = $1")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(prompt.as_deref(), Some("look again"), "it goes along to the follow-up");
    sqlx::query("DELETE FROM sessions WHERE id = $1").bind(&id).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(&pool).await.unwrap();
}
