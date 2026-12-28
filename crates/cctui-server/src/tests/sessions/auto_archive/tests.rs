use super::run;
use crate::events::tests::{rows_for_session, seed_session, seed_user_machine};
use crate::state::AppState;
use cctui_proto::adapter::{AdapterCommand, RemoveInitiator};
use cctui_proto::ws::DaemonFrameDown;
use serde_json::{Value, json};

async fn set_signals(
    pool: &sqlx::PgPool,
    id: &str,
    parent: Option<&str>,
    signals: [Option<&str>; 3],
    metadata: Value,
) {
    sqlx::query(
        "UPDATE sessions SET parent_id = COALESCE($2, parent_id), tempo = $3, \
                agent_state = $4, activity = $5, metadata = $6 WHERE id = $1",
    )
    .bind(id)
    .bind(parent)
    .bind(signals[0])
    .bind(signals[1])
    .bind(signals[2])
    .bind(metadata)
    .execute(pool)
    .await
    .unwrap();
}

async fn status_of(pool: &sqlx::PgPool, id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn archived_detail(pool: &sqlx::PgPool, id: &str) -> Value {
    for _ in 0..100 {
        let rows = rows_for_session(pool, id).await;
        if let Some(row) = rows
            .into_iter()
            .find(|r| r.kind == cctui_server_kernel::state_events::kind::SESSION_ARCHIVED)
        {
            return row.detail;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("no session.archived event for {id}");
}

const DONE: [Option<&str>; 3] = [Some("idle"), Some("done"), Some("success")];
const WORKING: [Option<&str>; 3] = [Some("active"), Some("working"), None];

#[tokio::test]
async fn sweep_waits_for_a_working_child_then_archives_once_both_are_done() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_waits_for_children")
    else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-kids").await;
    let parent = seed_session(&pool, uid, machine, Some("orch")).await;
    let child = seed_session(&pool, uid, machine, Some("kid")).await;
    set_signals(&pool, &parent, None, DONE, json!({"auto_archive": true})).await;
    set_signals(&pool, &child, Some(&parent), WORKING, json!({"relation": "subagent"})).await;

    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &parent).await, "active");
    assert_eq!(status_of(&pool, &child).await, "active");

    set_signals(&pool, &child, None, DONE, json!({"relation": "subagent"})).await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &parent).await, "archived");
    assert_eq!(status_of(&pool, &child).await, "archived");
    let detail = archived_detail(&pool, &parent).await;
    assert_eq!(detail["initiator"], "automatic");
    assert_eq!(detail["children"], 1);
    assert_eq!(detail["children_live"], 0);
}

#[tokio::test]
async fn an_automatic_archive_never_removes_a_working_child() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_spares_working_child")
    else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-spare").await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);
    let parent = seed_session(&pool, uid, machine, Some("orch")).await;
    let working = seed_session(&pool, uid, machine, Some("busy")).await;
    let finished = seed_session(&pool, uid, machine, Some("idle")).await;
    set_signals(&pool, &parent, None, DONE, json!({})).await;
    set_signals(&pool, &working, Some(&parent), WORKING, json!({"relation": "subagent"})).await;
    set_signals(&pool, &finished, Some(&parent), DONE, json!({"relation": "subagent"})).await;

    cctui_server_sessions::routes::sessions::archive_one(
        &state,
        &parent,
        false,
        RemoveInitiator::Automatic,
        cctui_server_kernel::state_events::Actor::Reaper,
    )
    .await
    .unwrap();

    let mut removed = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        if let DaemonFrameDown::Command { command, .. } = frame
            && let AdapterCommand::Remove { local_id, .. } = *command
        {
            removed.push(local_id);
        }
    }
    assert!(!removed.contains(&working), "a working child got a Remove: {removed:?}");
    assert!(removed.contains(&finished) && removed.contains(&parent), "{removed:?}");
    assert_eq!(status_of(&pool, &working).await, "active");
    assert_eq!(status_of(&pool, &finished).await, "archived");
    assert_eq!(status_of(&pool, &parent).await, "archived");
    let detail = archived_detail(&pool, &parent).await;
    assert_eq!(detail["children"], 1);
    assert_eq!(detail["children_live"], 1);
}

async fn reply(pool: &sqlx::PgPool, id: &str, text: &str) {
    message(pool, id, json!({"role": "assistant", "text": text})).await;
}

async fn message(pool: &sqlx::PgPool, id: &str, payload: Value) {
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload) VALUES ($1, 'message', $2)",
    )
    .bind(id)
    .bind(payload)
    .execute(pool)
    .await
    .unwrap();
}

async fn metadata_of(pool: &sqlx::PgPool, id: &str) -> Value {
    sqlx::query_scalar("SELECT metadata FROM sessions WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_session_armed_from_the_composer_archives_when_the_next_turn_ends() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_armed_live") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-armed").await;
    let parent = seed_session(&pool, uid, machine, Some("wrap")).await;
    let child = seed_session(&pool, uid, machine, Some("helper")).await;
    set_signals(&pool, &parent, None, DONE, json!({})).await;
    set_signals(&pool, &child, Some(&parent), WORKING, json!({"relation": "subagent"})).await;

    assert!(cctui_server_sessions::auto_archive::arm(&pool, &parent, true).await.unwrap());
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &parent).await, "active", "the done is the previous turn's");

    set_signals(&pool, &parent, None, WORKING, metadata_of(&pool, &parent).await).await;
    reply(&pool, &parent, "wrapped up").await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &parent).await, "active", "the turn is still running");

    set_signals(&pool, &parent, None, DONE, metadata_of(&pool, &parent).await).await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &parent).await, "active", "a child is still working");

    set_signals(&pool, &child, None, DONE, json!({"relation": "subagent"})).await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &parent).await, "archived");
    let metadata = metadata_of(&pool, &parent).await;
    assert_eq!(metadata["auto_archive"], false, "consumed: {metadata}");
    assert!(metadata.get("auto_archive_armed_at").is_none(), "{metadata}");
    assert_eq!(archived_detail(&pool, &parent).await["initiator"], "automatic");
}

#[tokio::test]
async fn a_cancelled_arm_leaves_the_session_listed() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_armed_cancel") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-cancel").await;
    let id = seed_session(&pool, uid, machine, Some("keep")).await;
    set_signals(&pool, &id, None, DONE, json!({})).await;

    assert!(cctui_server_sessions::auto_archive::arm(&pool, &id, true).await.unwrap());
    assert!(cctui_server_sessions::auto_archive::arm(&pool, &id, false).await.unwrap());
    reply(&pool, &id, "wrapped up").await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &id).await, "active");
    assert_eq!(metadata_of(&pool, &id).await["auto_archive"], false);

    sqlx::query("UPDATE sessions SET status = 'archived' WHERE id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        !cctui_server_sessions::auto_archive::arm(&pool, &id, true).await.unwrap(),
        "an archived session cannot be armed"
    );
}

#[tokio::test]
async fn an_armed_idle_session_waits_for_a_reply_after_arming() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_armed_idle") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-idle").await;
    let id = seed_session(&pool, uid, machine, Some("quiet")).await;
    set_signals(&pool, &id, None, DONE, json!({})).await;
    reply(&pool, &id, "previous turn").await;

    assert!(cctui_server_sessions::auto_archive::arm(&pool, &id, true).await.unwrap());
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &id).await, "active", "the done is the previous turn's");
    assert_eq!(metadata_of(&pool, &id).await["auto_archive"], true, "still armed");

    reply(&pool, &id, "next turn").await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &id).await, "archived");
    assert_eq!(archived_detail(&pool, &id).await["initiator"], "automatic");
}

/// Codex messages are stored as the app-server sends them, without a role.
#[tokio::test]
async fn an_armed_codex_session_archives_after_its_reply() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_armed_codex") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-codex").await;
    let id = seed_session(&pool, uid, machine, Some("codex")).await;
    set_signals(&pool, &id, None, DONE, json!({})).await;
    assert!(cctui_server_sessions::auto_archive::arm(&pool, &id, true).await.unwrap());

    message(&pool, &id, json!({"id": "u1", "type": "userMessage", "text": "wrap up"})).await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &id).await, "active", "only the person has spoken");

    message(&pool, &id, json!({"id": "a1", "type": "agentMessage", "text": "wrapped up"})).await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &id).await, "archived");
}

async fn scheduled_message(pool: &sqlx::PgPool, uid: uuid::Uuid, sid: &str) -> uuid::Uuid {
    let lane = cctui_server_sessions::inbox::store::session_lane(pool, uid, sid).await.unwrap();
    sqlx::query_scalar(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, payload, not_before, \
                                   next_attempt_at, batch_id) \
         VALUES ($1, $2, 'human', 'go on', '{\"kind\": \"scheduled_message\"}'::jsonb, \
                 now() + interval '2 days', now() + interval '2 days', gen_random_uuid()) \
         RETURNING id",
    )
    .bind(lane)
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn wake(pool: &sqlx::PgPool, sid: &str) {
    sqlx::query(
        "INSERT INTO session_timers (session_id, timer_at, timer_prompt) \
         VALUES ($1, now() + interval '10 minutes', 'look again')",
    )
    .bind(sid)
    .execute(pool)
    .await
    .unwrap();
}

/// The message is cancelled and the wake has fired.
async fn nothing_to_come(pool: &sqlx::PgPool, message: uuid::Uuid, woken: &str) {
    sqlx::query("UPDATE inbox_events SET status = 'cancelled' WHERE id = $1")
        .bind(message)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE session_timers SET timer_at = NULL, timer_prompt = NULL WHERE session_id = $1",
    )
    .bind(woken)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn archive_when_done_waits_for_a_message_or_a_wake_still_to_come() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_still_to_come") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-to-come").await;
    let messaged = seed_session(&pool, uid, machine, Some("messaged")).await;
    let woken = seed_session(&pool, uid, machine, Some("woken")).await;
    for id in [&messaged, &woken] {
        set_signals(&pool, id, None, DONE, json!({"auto_archive": true})).await;
    }
    let message = scheduled_message(&pool, uid, &messaged).await;
    wake(&pool, &woken).await;

    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &messaged).await, "active", "its message is still to come");
    assert_eq!(status_of(&pool, &woken).await, "active", "its wake is still to come");

    nothing_to_come(&pool, message, &woken).await;
    sqlx::query(
        "UPDATE inbox_events SET status = 'delivered', delivered_at = now(), \
             delivered_session_id = $2, delivered_as = 'reply' WHERE id = $1",
    )
    .bind(message)
    .bind(&messaged)
    .execute(&pool)
    .await
    .unwrap();
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &messaged).await, "active", "sent, its turn has not begun");
    reply(&pool, &messaged, "done").await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &messaged).await, "archived");
    assert_eq!(status_of(&pool, &woken).await, "archived");
}

/// The wake of `sid` is due and goes to its daemon.
async fn wake_up(state: &AppState, sid: &str) -> uuid::Uuid {
    use cctui_server_sessions::keepalive::{DueTimer, send_timer};
    let timer: DueTimer = sqlx::query_as(
        "WITH due AS (UPDATE session_timers SET timer_at = now() - interval '1 second' \
                       WHERE session_id = $1 RETURNING *) \
         SELECT s.id, s.status, s.tempo, s.soft_limit_reason, s.ended_at, \
                due.timer_prompt AS prompt, due.timer_at AS due_at, due.timer_ticks \
           FROM due JOIN sessions s ON s.id = due.session_id",
    )
    .bind(sid)
    .fetch_one(&state.pool)
    .await
    .unwrap();
    send_timer(state, &timer).await;
    timer.wake_id()
}

#[tokio::test]
async fn a_session_just_woken_is_not_archived_before_its_turn_starts() {
    let Some(url) = cctui_server_kernel::test_support::db_url("auto_archive_just_woken") else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    let (uid, machine) = seed_user_machine(&pool, "aa-woken").await;
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    state.bus.register_daemon(machine, uuid::Uuid::new_v4(), tx);
    let armed = seed_session(&pool, uid, machine, Some("armed")).await;
    let silent = seed_session(&pool, uid, machine, Some("silent")).await;
    set_signals(&pool, &armed, None, DONE, json!({"auto_archive": true})).await;
    reply(&pool, &armed, "the turn before").await;
    set_signals(&pool, &silent, None, DONE, json!({})).await;
    sqlx::query(
        "UPDATE sessions SET last_heartbeat = now() - interval '2 days' WHERE user_id = $1",
    )
    .bind(uid)
    .execute(&pool)
    .await
    .unwrap();
    let mut commands = Vec::new();
    for sid in [&armed, &silent] {
        wake(&pool, sid).await;
        commands.push(wake_up(&state, sid).await);
        assert!(rx.try_recv().is_ok(), "the wake went to the daemon");
    }

    run(&state, Some(uid)).await;
    for sid in [&armed, &silent] {
        assert_eq!(status_of(&pool, sid).await, "active", "still awaiting the verdict");
    }

    for command in commands {
        assert!(
            cctui_server_sessions::keepalive::wake_received(&pool, machine, command).await.unwrap()
        );
    }
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &armed).await, "active", "it still shows the turn before");
    let still_silent: bool = sqlx::query_scalar(
        "SELECT last_heartbeat < now() - interval '1 hour' FROM sessions WHERE id = $1",
    )
    .bind(&silent)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!still_silent, "the archive of silent sessions passes it over");
    let metadata = metadata_of(&pool, &silent).await;
    assert!(metadata.get("auto_archive_woken_at").is_none(), "nobody armed it: {metadata}");

    reply(&pool, &armed, "looked again").await;
    run(&state, Some(uid)).await;
    assert_eq!(status_of(&pool, &armed).await, "archived");
}

#[tokio::test]
async fn a_silent_session_is_kept_while_a_message_or_a_wake_is_still_to_come() {
    let Some(url) = cctui_server_kernel::test_support::db_url("silent_archive_still_to_come")
    else {
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    let mut state = AppState::for_test(pool.clone());
    // The test database is shared: no other test's session is this old.
    state.config.archive_after_secs = 25 * 365 * 24 * 3600;
    let (uid, machine) = seed_user_machine(&pool, "silent-to-come").await;
    let messaged = seed_session(&pool, uid, machine, Some("messaged")).await;
    let woken = seed_session(&pool, uid, machine, Some("woken")).await;
    let follows_up = seed_session(&pool, uid, machine, Some("follows up")).await;
    let silent = seed_session(&pool, uid, machine, Some("silent")).await;
    let subagent = seed_session(&pool, uid, machine, Some("subagent")).await;
    sqlx::query(
        "UPDATE sessions SET parent_id = $2, \
             metadata = COALESCE(metadata, '{}'::jsonb) || '{\"relation\": \"subagent\"}'::jsonb \
         WHERE id = $1",
    )
    .bind(&subagent)
    .bind(&messaged)
    .execute(&pool)
    .await
    .unwrap();
    cctui_server_sessions::guard_step::record(
        silent.clone(),
        cctui_proto::guard_step::GuardStepState { step: 2, ..Default::default() },
    );
    state.bus.register_session_stream(&silent);
    let message = scheduled_message(&pool, uid, &messaged).await;
    wake(&pool, &woken).await;
    let long_timer = scheduled_message(&pool, uid, &follows_up).await;
    let its_timer = scheduled_message(&pool, uid, &subagent).await;
    for (timer, session) in [(long_timer, &follows_up), (its_timer, &subagent)] {
        sqlx::query(
            "UPDATE inbox_events SET source = 'timer', parent_session_id = $2 WHERE id = $1",
        )
        .bind(timer)
        .bind(session)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE sessions SET last_heartbeat = now() - interval '30 years' WHERE user_id = $1",
    )
    .bind(uid)
    .execute(&pool)
    .await
    .unwrap();

    crate::auto_archive_stale(&state).await;
    assert_eq!(status_of(&pool, &messaged).await, "active", "its message is still to come");
    assert_eq!(status_of(&pool, &woken).await, "active", "its wake is still to come");
    assert_eq!(status_of(&pool, &follows_up).await, "archived", "a long timer follows up");
    assert_eq!(status_of(&pool, &subagent).await, "active", "a subagent is woken in place");
    assert_eq!(status_of(&pool, &silent).await, "archived");
    assert_eq!(cctui_server_sessions::guard_step::get(&silent), None, "its step goes with it");
    assert!(state.bus.subscribe_session(&silent).is_none(), "and so does its stream");

    nothing_to_come(&pool, message, &woken).await;
    crate::auto_archive_stale(&state).await;
    assert_eq!(status_of(&pool, &messaged).await, "archived");
    assert_eq!(status_of(&pool, &woken).await, "archived");
}
