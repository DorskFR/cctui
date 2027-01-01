use chrono::{Duration, Utc};
use sqlx::PgPool;

use super::{Accepted, TimerRequest, archive, schedule};
use crate::state::AppState;
use cctui_server_kernel::test_support::seed_session;

fn request(delay_secs: u32) -> TimerRequest {
    TimerRequest { delay_secs, prompt: " check the CI run ".into(), tool_use_id: "toolu_1".into() }
}

async fn state(name: &str) -> Option<AppState> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("connect test db");
    Some(AppState::for_test(pool))
}

async fn timer_events(pool: &PgPool, sid: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM inbox_events WHERE source = 'timer' AND parent_session_id = $1",
    )
    .bind(sid)
    .fetch_one(pool)
    .await
    .unwrap()
}

type EventRow = (String, String, String, chrono::DateTime<Utc>, String);

#[tokio::test]
async fn a_timer_under_the_ttl_arms_a_tick_that_waits_for_its_session() {
    let Some(state) = state("a_timer_under_the_ttl_arms_a_tick").await else { return };
    let pool = &state.pool;
    let (_, sid) = seed_session(pool, "timer-tick").await;
    let now = Utc::now();
    let accepted = schedule(&state, &sid, &request(600), now).await.unwrap().unwrap();
    assert_eq!(accepted, Accepted::Tick { fires_at: now + Duration::seconds(600) });
    assert_eq!(timer_events(pool, &sid).await, 0, "a tick writes no inbox event");

    sqlx::query(
        "UPDATE session_timers SET timer_at = now() - interval '1 second' \
         WHERE session_id = $1",
    )
    .bind(&sid)
    .execute(pool)
    .await
    .unwrap();
    let due = cctui_server_sessions::keepalive::due_timers(pool).await.unwrap();
    let mine: Vec<_> = due.iter().filter(|t| t.id == sid).collect();
    assert_eq!(mine.len(), 1);
    assert_eq!((mine[0].prompt.as_str(), mine[0].timer_ticks), ("check the CI run", 0));

    let ask = "INSERT INTO open_prompts (session_id, kind, request_id, event) \
               VALUES ($1, 'question', '', '{}'::jsonb)";
    let tool = "INSERT INTO stream_events (session_id, event_type, payload) \
                VALUES ($1, 'tool_use', '{}'::jsonb)";
    let reply = "INSERT INTO stream_events (session_id, event_type, turn_id, payload) \
                 VALUES ($1, 'message', gen_random_uuid(), \
                 '{\"role\": \"assistant\", \"text\": \"ok\"}'::jsonb)";
    let close = "DELETE FROM open_prompts WHERE session_id = $1";
    let end = "INSERT INTO stream_events (session_id, event_type, payload) \
                VALUES ($1, 'message', '{\"role\":\"turn_annotation\",\"annotation\":\"turn_duration\"}')";
    let cut_off = "INSERT INTO stream_events (session_id, event_type, payload, created_at) \
                   VALUES ($1, 'message', '{\"role\":\"system_marker\",\"text\":\"[Request interrupted by user]\"}', \
                           now() - interval '1 minute')";
    for (tempo, state, change, fires) in [
        ("active", "working", reply, false),
        ("idle", "working", ask, false),
        ("blocked", "blocked", reply, false),
        ("idle", "working", close, false),
        ("idle", "working", end, true),
        ("blocked", "blocked", tool, false),
        ("blocked", "blocked", reply, true),
        ("active", "working", close, false),
        ("active", "working", cut_off, true),
    ] {
        sqlx::query(change).bind(&sid).execute(pool).await.unwrap();
        sqlx::query("UPDATE sessions SET tempo = $2, agent_state = $3 WHERE id = $1")
            .bind(&sid)
            .bind(tempo)
            .bind(state)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE session_timers SET timer_at = now() - interval '1 second', \
             timer_prompt = 'again', timer_ticks = 0 WHERE session_id = $1",
        )
        .bind(&sid)
        .execute(pool)
        .await
        .unwrap();
        let due = cctui_server_sessions::keepalive::due_timers(pool).await.unwrap();
        assert_eq!(due.iter().any(|t| t.id == sid), fires, "{tempo}/{state} after {change}");
    }
    sqlx::query("DELETE FROM session_timers WHERE session_id = $1")
        .bind(&sid)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_long_timer_keeps_a_subagent_and_a_pinned_run_in_place() {
    let Some(state) = state("a_long_timer_keeps_a_subagent").await else { return };
    let pool = &state.pool;
    let (uid, parent) = seed_session(pool, "timer-parent").await;
    let child = format!("{parent}-child");
    let run = format!("{parent}-run");
    for (id, under, relation, pinned) in
        [(&child, Some(&parent), "subagent", false), (&run, None, "root", true)]
    {
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
                 adapter_id, parent_id, pinned, metadata) \
             SELECT $2, machine_id, machine_uuid, user_id, working_dir, 'active', adapter_id, $3, \
                    $5, jsonb_build_object('relation', $4::text) FROM sessions WHERE id = $1",
        )
        .bind(&parent)
        .bind(id)
        .bind(under)
        .bind(relation)
        .bind(pinned)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO inbox_lanes (user_id, key, session_id) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("preset:{run}"))
        .bind(&run)
        .execute(pool)
        .await
        .unwrap();

    for id in [&child, &run] {
        let set = schedule(&state, id, &request(7200), Utc::now()).await.unwrap().unwrap();
        let Accepted::Event { event_id, archives, .. } = set else { panic!("{set:?}") };
        assert!(!archives, "{id} is woken in place");
        let lane: String = sqlx::query_scalar(
            "SELECT l.key FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id \
             WHERE e.id = $1",
        )
        .bind(event_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(lane, format!("session:{id}"));
    }
}

#[tokio::test]
async fn the_timer_budget_refuses_a_wake_past_the_tick_budget() {
    let Some(state) = state("the_timer_budget_refuses_a_wake").await else { return };
    let (_, sid) = seed_session(&state.pool, "timer-budget").await;
    sqlx::query("INSERT INTO session_timers (session_id, timer_ticks) VALUES ($1, 6)")
        .bind(&sid)
        .execute(&state.pool)
        .await
        .unwrap();
    let refused = schedule(&state, &sid, &request(600), Utc::now()).await.unwrap();
    assert!(refused.unwrap_err().contains("budget"));
}

#[tokio::test]
async fn a_timer_over_the_ttl_queues_an_event_and_archives_the_session() {
    let Some(state) = state("a_timer_over_the_ttl_queues_an_event").await else { return };
    let pool = &state.pool;
    let (_, sid) = seed_session(pool, "timer-event").await;
    let now = Utc::now();
    let Accepted::Event { fires_at, event_id, deduplicated, archives, waits } =
        schedule(&state, &sid, &request(7200), now).await.unwrap().unwrap()
    else {
        panic!("over the TTL is an inbox event");
    };
    assert!(!deduplicated && archives && !waits);
    assert_eq!(fires_at, now + Duration::seconds(7200));
    let (source_id, body, status, not_before, lane_key): EventRow = sqlx::query_as(
        "SELECT e.source_id, e.body, e.status, e.not_before, l.key \
             FROM inbox_events e JOIN inbox_lanes l ON l.id = e.lane_id WHERE e.id = $1",
    )
    .bind(event_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(source_id, format!("{sid}:toolu_1"));
    assert_eq!((body.as_str(), status.as_str()), ("check the CI run", "pending"));
    assert_eq!(lane_key, format!("session:{sid}"));
    assert!((not_before - fires_at).num_milliseconds().abs() < 1000);

    let retry = schedule(&state, &sid, &request(7200), now).await.unwrap().unwrap();
    assert!(matches!(retry, Accepted::Event { deduplicated: true, archives: false, .. }));
    assert_eq!(timer_events(pool, &sid).await, 1);

    assert!(archive(&state, &sid).await.unwrap());
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(status, "archived");
}

#[tokio::test]
async fn a_long_timer_leaves_the_session_open_for_a_message_still_to_come() {
    let Some(state) = state("a_long_timer_leaves_the_session_open").await else { return };
    let pool = &state.pool;
    let (uid, sid) = seed_session(pool, "timer-message").await;
    let lane = cctui_server_sessions::inbox::store::session_lane(pool, uid, &sid).await.unwrap();
    sqlx::query(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, payload, not_before, \
                                   next_attempt_at, batch_id) \
         VALUES ($1, $2, 'human', 'go on', '{\"kind\": \"scheduled_message\"}'::jsonb, \
                 now() + interval '1 hour', now() + interval '1 hour', gen_random_uuid())",
    )
    .bind(lane)
    .bind(uid)
    .execute(pool)
    .await
    .unwrap();
    let set = schedule(&state, &sid, &request(7200), Utc::now()).await.unwrap().unwrap();
    assert!(
        matches!(set, Accepted::Event { archives: true, waits: true, .. }),
        "the agent is not told that its session goes shortly: {set:?}"
    );

    assert!(!archive(&state, &sid).await.unwrap());
    let (status, armed): (String, Option<String>) =
        sqlx::query_as("SELECT status, metadata->>'auto_archive' FROM sessions WHERE id = $1")
            .bind(&sid)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(status, "active", "the archive would lose the message");
    assert_eq!(armed.as_deref(), Some("true"), "it is archived once the message was answered");
}
