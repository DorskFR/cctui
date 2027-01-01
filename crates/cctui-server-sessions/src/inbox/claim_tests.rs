use sqlx::PgPool;
use uuid::Uuid;

use super::Source;
use super::claim::{
    BatchEvent, Held, LaneFilter, claim_batch, claim_lanes, defer, mark_delivered,
    reclaim_stranded, record_failure, release_lane,
};
use super::store::{NewEvent, insert_event, session_lane};
use super::store_tests::seed_session;
use super::verdict::{Applied, apply, settle_sent};
use crate::outbox::{MAX_ATTEMPTS, Retry};

async fn pool(name: &str) -> Option<PgPool> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    Some(
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&url)
            .await
            .expect("connect test db"),
    )
}

async fn lane_with_events(pool: &PgPool, name: &str, bodies: &[&str]) -> (Uuid, String) {
    let (uid, sid) = seed_session(pool, name).await;
    let lane = session_lane(pool, uid, &sid).await.unwrap();
    for body in bodies {
        insert_event(
            pool,
            &NewEvent {
                lane_id: lane,
                user_id: uid,
                source: Source::N8n,
                source_id: Some(&Uuid::new_v4().to_string()),
                body,
                payload: None,
                not_before: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    }
    (lane, sid)
}

const fn only(lane: Uuid) -> LaneFilter {
    LaneFilter { lane: Some(lane), machine: None }
}

async fn claimable(pool: &PgPool, lane: Uuid) -> bool {
    let claimed = claim_lanes(pool, 10, only(lane)).await.unwrap();
    let Some(held) = claimed.first() else { return false };
    assert_eq!(release_lane(pool, lane, held.claim_token).await.unwrap(), 1);
    true
}

async fn exec(pool: &PgPool, sql: &'static str, id: &str) {
    sqlx::query(sql).bind(id).execute(pool).await.unwrap();
}

async fn event_rows(pool: &PgPool, lane: Uuid) -> Vec<(String, i32, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT status, attempts, batch_id FROM inbox_events WHERE lane_id = $1 ORDER BY seq",
    )
    .bind(lane)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The page shows a tapped answer as sent, so it goes in as a typed message does.
#[tokio::test]
async fn a_tapped_answer_waits_for_no_turn_but_for_an_open_prompt() {
    let Some(pool) = pool("inbox_answer_in_a_turn").await else { return };
    let (lane, sid) = lane_with_events(&pool, "answer-in-a-turn", &["a webhook"]).await;
    exec(
        &pool,
        "UPDATE sessions SET tempo = 'active', agent_state = 'working' WHERE id = $1",
        &sid,
    )
    .await;
    assert!(!claimable(&pool, lane).await, "a webhook waits for the turn");
    sqlx::query(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, payload, batch_id) \
         SELECT id, user_id, 'human', 'yes', \
                '{\"kind\": \"scheduled_message\", \"origin\": \"user_action\"}'::jsonb, \
                gen_random_uuid() \
         FROM inbox_lanes WHERE id = $1",
    )
    .bind(lane)
    .execute(&pool)
    .await
    .unwrap();

    exec(&pool, OPENS_A_PROMPT, &sid).await;
    assert!(!claimable(&pool, lane).await, "typed into a prompt, it would answer that one");
    exec(&pool, CLOSES_IT, &sid).await;
    exec(&pool, "UPDATE sessions SET soft_limit_reason = 'usage' WHERE id = $1", &sid).await;
    assert!(!claimable(&pool, lane).await, "the account takes nothing now");
    exec(&pool, "UPDATE sessions SET soft_limit_reason = NULL WHERE id = $1", &sid).await;

    assert!(claimable(&pool, lane).await, "the answer goes into the running turn");
    let taken = claim_batch(&pool, lane).await.unwrap();
    let bodies: Vec<&str> = taken.iter().map(|e| e.body.as_str()).collect();
    assert_eq!(bodies, ["yes"], "and takes nothing along that has to wait");
}

#[tokio::test]
async fn two_concurrent_lane_claims_have_one_winner() {
    let Some(pool) = pool("inbox_claim_race").await else { return };
    let (lane, _) = lane_with_events(&pool, "claim-race", &["one"]).await;
    let (a, b) =
        tokio::join!(claim_lanes(&pool, 10, only(lane)), claim_lanes(&pool, 10, only(lane)));
    let won: Vec<_> = a.unwrap().into_iter().chain(b.unwrap()).collect();
    assert_eq!(won.len(), 1, "exactly one replica holds the lane");
    assert!(claim_lanes(&pool, 10, only(lane)).await.unwrap().is_empty(), "lease still held");
    release_lane(&pool, lane, won[0].claim_token).await.unwrap();
    assert!(claimable(&pool, lane).await, "released lanes are claimable again");
}

#[tokio::test]
async fn mid_turn_blocked_limited_and_paused_lanes_are_not_claimable() {
    let Some(pool) = pool("inbox_not_claimable").await else { return };
    let (lane, sid) = lane_with_events(&pool, "not-claimable", &["one"]).await;
    let lane_id = lane.to_string();
    assert!(claimable(&pool, lane).await);
    let blockers = [
        ("UPDATE sessions SET tempo = 'active' WHERE id = $1", "mid-turn tempo"),
        ("UPDATE sessions SET agent_state = 'working' WHERE id = $1", "working"),
        ("UPDATE sessions SET agent_state = 'running' WHERE id = $1", "running"),
        ("UPDATE sessions SET tempo = 'blocked' WHERE id = $1", "blocked"),
        ("UPDATE sessions SET soft_limit_reason = 'usage' WHERE id = $1", "soft limited"),
    ];
    let reset = "UPDATE sessions SET tempo = NULL, agent_state = NULL, soft_limit_reason = NULL \
                 WHERE id = $1";
    for (sql, why) in blockers {
        exec(&pool, sql, &sid).await;
        assert!(!claimable(&pool, lane).await, "{why} must not be claimable");
        exec(&pool, reset, &sid).await;
    }
    exec(&pool, "UPDATE inbox_lanes SET paused = true WHERE id = $1::uuid", &lane_id).await;
    assert!(!claimable(&pool, lane).await, "paused must not be claimable");
    exec(&pool, "UPDATE inbox_lanes SET paused = false WHERE id = $1::uuid", &lane_id).await;
    assert!(claimable(&pool, lane).await);
    let pending: Vec<String> =
        event_rows(&pool, lane).await.into_iter().map(|(status, ..)| status).collect();
    assert_eq!(pending, ["pending"], "a skipped lane costs its events nothing");
}

const ASKS: &str = "UPDATE sessions SET tempo = 'blocked', agent_state = 'blocked' WHERE id = $1";
const SAYS: &str = "INSERT INTO stream_events (session_id, event_type, turn_id, payload) \
     VALUES ($1, 'message', gen_random_uuid(), '{\"role\": \"assistant\", \"text\": \"Shall I go on?\"}')";
const CALLS_A_TOOL: &str = "INSERT INTO stream_events (session_id, event_type, payload) \
     VALUES ($1, 'tool_use', '{}'::jsonb)";
const FINISHES_A_TURN: &str = "INSERT INTO stream_events (session_id, event_type, turn_id, payload) \
     VALUES ($1, 'message', gen_random_uuid(), \
             '{\"role\":\"turn_annotation\",\"annotation\":\"turn_duration\"}')";
const OPENS_A_PROMPT: &str = "INSERT INTO open_prompts (session_id, kind, request_id, event) \
     VALUES ($1, 'question', '', '{}'::jsonb)";
const CLOSES_IT: &str = "DELETE FROM open_prompts WHERE session_id = $1";

/// Queues what the user scheduled and the agent's own wake on `lane`.
async fn queue_the_users_message_and_a_wake(pool: &PgPool, lane: Uuid, sid: &str) {
    sqlx::query(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, payload, batch_id) \
         SELECT id, user_id, 'human', 'yes, go on', '{\"kind\": \"scheduled_message\"}'::jsonb, \
                gen_random_uuid() \
         FROM inbox_lanes WHERE id = $1",
    )
    .bind(lane)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO inbox_events (lane_id, user_id, source, body, parent_session_id) \
         SELECT id, user_id, 'timer', 'look again', $2 FROM inbox_lanes WHERE id = $1",
    )
    .bind(lane)
    .bind(sid)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_question_holds_a_webhook_but_not_the_users_message_or_the_agents_wake() {
    let Some(pool) = pool("inbox_past_a_question").await else { return };
    let (lane, sid) = lane_with_events(&pool, "past-a-question", &["ticket moved"]).await;
    exec(&pool, ASKS, &sid).await;
    exec(&pool, SAYS, &sid).await;
    assert!(!claimable(&pool, lane).await, "a webhook waits for the user's answer");

    queue_the_users_message_and_a_wake(&pool, lane, &sid).await;
    assert!(claimable(&pool, lane).await);
    exec(&pool, OPENS_A_PROMPT, &sid).await;
    assert!(!claimable(&pool, lane).await, "everything waits at an open prompt");
    exec(&pool, CLOSES_IT, &sid).await;
    exec(&pool, CALLS_A_TOOL, &sid).await;
    assert!(!claimable(&pool, lane).await, "the block may be a prompt nobody reported");
    exec(&pool, SAYS, &sid).await;
    exec(&pool, "UPDATE sessions SET tempo = 'active' WHERE id = $1", &sid).await;
    assert!(!claimable(&pool, lane).await, "everything waits for a running turn");
    exec(&pool, ASKS, &sid).await;

    let mut taken = Vec::new();
    for _ in 0..3 {
        let batch = claim_batch(&pool, lane).await.unwrap();
        taken.push(batch.into_iter().map(|e| e.body).collect::<Vec<_>>());
    }
    assert_eq!(taken, [vec!["yes, go on".to_owned()], vec!["look again".to_owned()], vec![]]);

    exec(&pool, "UPDATE sessions SET tempo = 'idle', agent_state = 'idle' WHERE id = $1", &sid)
        .await;
    assert!(claimable(&pool, lane).await, "the question was answered");
    assert_eq!(claim_batch(&pool, lane).await.unwrap()[0].body, "ticket moved");
}

#[tokio::test]
async fn a_wake_waits_if_a_turn_starts_after_the_lane_was_claimed() {
    let Some(pool) = pool("inbox_turn_after_lane_claim").await else { return };
    let (lane, sid) = lane_with_events(&pool, "turn-after-lane-claim", &[]).await;
    queue_the_users_message_and_a_wake(&pool, lane, &sid).await;
    exec(&pool, "UPDATE sessions SET tempo = 'idle', agent_state = 'working' WHERE id = $1", &sid)
        .await;
    exec(&pool, FINISHES_A_TURN, &sid).await;
    let lanes = claim_lanes(&pool, 1, only(lane)).await.unwrap();
    assert_eq!(lanes.len(), 1, "the previous turn is over");

    exec(&pool, "UPDATE sessions SET tempo = 'active' WHERE id = $1", &sid).await;
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty(), "a new turn is running");
    exec(&pool, "UPDATE sessions SET status = 'inactive' WHERE id = $1", &sid).await;
    release_lane(&pool, lane, lanes[0].claim_token).await.unwrap();
    assert!(!claimable(&pool, lane).await, "an inactive session can still be mid-turn");
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty());

    exec(&pool, "UPDATE sessions SET status = 'active', tempo = 'idle' WHERE id = $1", &sid).await;
    exec(&pool, CALLS_A_TOOL, &sid).await;
    assert!(!claimable(&pool, lane).await, "idle between tools is not a turn end");
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty());
    exec(&pool, FINISHES_A_TURN, &sid).await;
    exec(&pool, OPENS_A_PROMPT, &sid).await;
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty(), "a prompt is open");
    exec(&pool, CLOSES_IT, &sid).await;
    assert!(event_rows(&pool, lane).await.iter().all(|(s, a, _)| s == "pending" && *a == 0));
    assert_eq!(claim_batch(&pool, lane).await.unwrap()[0].source, "human");
    assert_eq!(claim_batch(&pool, lane).await.unwrap()[0].source, "timer");
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty());
}

/// A turn that is interrupted, fails or dies has no `turn_duration`. Nothing may wait for it.
#[tokio::test]
async fn a_turn_without_an_end_holds_nothing_for_ever() {
    const INTERRUPTS: &str = "INSERT INTO stream_events (session_id, event_type, payload) \
         VALUES ($1, 'message', \
             '{\"role\": \"system_marker\", \"text\": \"[Request interrupted by user for tool use]\"}')";
    const FAILS: &str = "INSERT INTO stream_events (session_id, event_type, payload) \
         VALUES ($1, 'message', '{\"role\": \"assistant\", \"text\": \"API Error: 500\"}')";
    const LATER: &str = "UPDATE stream_events SET created_at = now() - interval '3 minutes' \
         WHERE session_id = $1";
    const MUCH_LATER: &str = "WITH old AS (UPDATE stream_events \
             SET created_at = now() - interval '11 minutes' WHERE session_id = $1) \
         UPDATE sessions SET last_heartbeat = now() - interval '11 minutes' WHERE id = $1";
    const CALLS_ANOTHER: &str = "INSERT INTO stream_events (session_id, event_type, payload) \
         VALUES ($1, 'tool_use', '{\"tool\": \"Bash\"}')";
    const IDLE: &str = "UPDATE sessions SET tempo = 'idle', agent_state = 'working' WHERE id = $1";
    const ACTIVE: &str =
        "UPDATE sessions SET tempo = 'active', agent_state = 'working' WHERE id = $1";
    const AWAY: &str = "UPDATE sessions SET status = 'inactive', tempo = 'idle', \
         agent_state = 'working' WHERE id = $1";
    const AWAY_ACTIVE: &str = "UPDATE sessions SET status = 'inactive', tempo = 'active', \
         agent_state = 'working' WHERE id = $1";
    let Some(pool) = pool("inbox_turn_without_end").await else { return };
    let cases = [
        ("interrupted", IDLE, INTERRUPTS, None),
        ("interrupted-first-turn", ACTIVE, INTERRUPTS, Some(LATER)),
        ("failed", IDLE, FAILS, Some(LATER)),
        ("died-idle", AWAY, CALLS_ANOTHER, Some(LATER)),
        ("killed", ACTIVE, CALLS_ANOTHER, Some(MUCH_LATER)),
        ("died-active", AWAY_ACTIVE, CALLS_ANOTHER, Some(MUCH_LATER)),
    ];
    for (name, state, last, later) in cases {
        let (lane, sid) = lane_with_events(&pool, name, &[]).await;
        queue_the_users_message_and_a_wake(&pool, lane, &sid).await;
        exec(&pool, state, &sid).await;
        exec(&pool, CALLS_A_TOOL, &sid).await;
        assert!(!claimable(&pool, lane).await, "{name}: the turn runs");
        exec(&pool, last, &sid).await;
        if let Some(later) = later {
            assert!(!claimable(&pool, lane).await, "{name}: it may still run");
            exec(&pool, later, &sid).await;
        }
        assert!(claimable(&pool, lane).await, "{name}: the turn is over");
        assert!(!claim_batch(&pool, lane).await.unwrap().is_empty(), "{name}");
    }
}

/// A question sends no events while it waits, so its session goes inactive and looks cut off.
#[tokio::test]
async fn an_open_prompt_holds_everything_however_long_it_waits() {
    const QUIET: &str = "WITH old AS (UPDATE stream_events \
             SET created_at = now() - interval '3 hours' WHERE session_id = $1) \
         UPDATE sessions SET status = 'inactive', tempo = 'blocked', agent_state = 'blocked', \
             last_heartbeat = now() - interval '3 hours' WHERE id = $1";
    let Some(pool) = pool("inbox_quiet_prompt").await else { return };
    let (lane, sid) = lane_with_events(&pool, "quiet-prompt", &["a webhook"]).await;
    queue_the_users_message_and_a_wake(&pool, lane, &sid).await;
    exec(&pool, CALLS_A_TOOL, &sid).await;
    exec(&pool, OPENS_A_PROMPT, &sid).await;
    exec(&pool, QUIET, &sid).await;
    assert!(!claimable(&pool, lane).await, "it would dismiss the question");
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty());

    exec(&pool, CLOSES_IT, &sid).await;
    assert!(claimable(&pool, lane).await, "answered: nothing is lost");
}

#[tokio::test]
async fn a_scheduled_message_waits_until_the_machine_of_its_session_is_back() {
    const BACK: &str = "UPDATE sessions SET status = 'active', ended_at = NULL, end_reason = NULL \
         WHERE id = $1";
    let Some(pool) = pool("inbox_machine_away").await else { return };
    let (lane, sid) = lane_with_events(&pool, "machine-away", &[]).await;
    queue_the_users_message_and_a_wake(&pool, lane, &sid).await;
    exec(&pool, "DELETE FROM inbox_events WHERE source = 'timer' AND parent_session_id = $1", &sid)
        .await;
    for away in [
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'daemon_lost' \
         WHERE id = $1",
        "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'machine_offline' \
         WHERE id = $1",
    ] {
        exec(&pool, away, &sid).await;
        assert!(!claimable(&pool, lane).await, "it is not given up, nor does it cost a try");
        assert!(claim_batch(&pool, lane).await.unwrap().is_empty());
        exec(&pool, BACK, &sid).await;
        assert!(claimable(&pool, lane).await, "the machine is back");
    }

    let over = "UPDATE sessions SET status = 'ended', ended_at = now(), end_reason = 'exited' \
         WHERE id = $1";
    exec(&pool, over, &sid).await;
    assert!(claimable(&pool, lane).await, "nothing brings this one back");
    exec(&pool, "UPDATE sessions SET end_reason = 'daemon_lost' WHERE id = $1", &sid).await;
    assert!(!claimable(&pool, lane).await);
    let aged = "UPDATE inbox_events SET not_before = now() - interval '8 days' \
         WHERE lane_id = $1::uuid";
    exec(&pool, aged, &lane.to_string()).await;
    assert!(claimable(&pool, lane).await, "after a week the user hears that it failed");
}

#[tokio::test]
async fn a_queued_spawn_is_claimable_only_while_its_machine_is_reachable() {
    let Some(pool) = pool("inbox_queued_claimable").await else { return };
    let (lane, sid) = lane_with_events(&pool, "queued-claim", &["launch"]).await;
    exec(&pool, "UPDATE sessions SET status = 'queued' WHERE id = $1", &sid).await;
    let machine: Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(&sid)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE machines SET last_seen_at = now() - interval '2 hours' WHERE id = $1")
        .bind(machine)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!claimable(&pool, lane).await, "offline machine");

    let woke = LaneFilter { lane: Some(lane), machine: Some(machine) };
    let woken = claim_lanes(&pool, 10, woke).await.unwrap();
    assert_eq!(woken.len(), 1, "daemon just connected");
    release_lane(&pool, lane, woken[0].claim_token).await.unwrap();
    let other = LaneFilter { lane: Some(lane), machine: Some(Uuid::new_v4()) };
    assert!(claim_lanes(&pool, 10, other).await.unwrap().is_empty(), "another machine woke");

    sqlx::query("UPDATE machines SET last_seen_at = now() WHERE id = $1")
        .bind(machine)
        .execute(&pool)
        .await
        .unwrap();
    assert!(claimable(&pool, lane).await, "heartbeat inside the online window");
}

#[tokio::test]
async fn three_due_events_batch_into_one_marked_turn() {
    let Some(pool) = pool("inbox_batch_three").await else { return };
    let (lane, _) = lane_with_events(&pool, "batch", &["first", "second", "third"]).await;
    let claimed = claim_lanes(&pool, 10, only(lane)).await.unwrap();
    assert_eq!(claimed.len(), 1);
    let events = claim_batch(&pool, lane).await.unwrap();
    assert_eq!(events.len(), 3);
    assert!(events.iter().all(|e| e.batch_id == events[0].batch_id), "one batch, one fate");
    let text = super::deliver::batch_text(&events, Vec::new).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "[cctui inbox: 3 events]");
    for (line, (n, body)) in lines[1..].iter().zip([(1, "first"), (2, "second"), (3, "third")]) {
        assert!(line.starts_with(&format!("{n}. (n8n, ")), "{line}");
        assert!(line.ends_with(&format!(") {body}")), "{line}");
    }
    let rebatched = claim_batch(&pool, lane).await.unwrap();
    assert!(rebatched.is_empty(), "claimed events are not batched twice");
}

#[tokio::test]
async fn a_preset_sets_how_many_events_go_into_one_batch() {
    let Some(pool) = pool("inbox_preset_max_batch").await else { return };
    let (lane, _) = lane_with_events(&pool, "max-batch", &["1", "2", "3", "4", "5"]).await;
    let preset: Uuid = sqlx::query_scalar(
        "WITH p AS (INSERT INTO presets (user_id, name, prompt, machine_id, working_dir, \
                        adapter_id, max_batch) \
                    SELECT l.user_id, 'triage', 'triage', s.machine_uuid, '/w', 'claude-code', 2 \
                      FROM inbox_lanes l JOIN sessions s ON s.id = l.session_id WHERE l.id = $1 \
                    RETURNING id) \
         UPDATE inbox_lanes SET preset_id = p.id FROM p WHERE inbox_lanes.id = $1 RETURNING p.id",
    )
    .bind(lane)
    .fetch_one(&pool)
    .await
    .unwrap();
    let first = claim_batch(&pool, lane).await.unwrap();
    let second = claim_batch(&pool, lane).await.unwrap();
    assert_eq!((first.len(), second.len()), (2, 2));
    assert_ne!(first[0].batch_id, second[0].batch_id);

    sqlx::query("UPDATE presets SET max_batch = 1 WHERE id = $1")
        .bind(preset)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE inbox_events SET status = 'pending', next_attempt_at = now() WHERE batch_id = $1",
    )
    .bind(first[0].batch_id)
    .execute(&pool)
    .await
    .unwrap();
    let again = claim_batch(&pool, lane).await.unwrap();
    assert_eq!((again.len(), again[0].batch_id), (2, first[0].batch_id), "taken again whole");
    let rest = claim_batch(&pool, lane).await.unwrap();
    assert_eq!(rest.iter().map(|e| e.body.as_str()).collect::<Vec<_>>(), ["5"]);
}

#[tokio::test]
async fn a_failing_batch_backs_off_then_dead_letters() {
    let Some(pool) = pool("inbox_retry_dead").await else { return };
    let (lane, _) = lane_with_events(&pool, "retry", &["flaky"]).await;
    let held = claim_batch(&pool, lane).await.unwrap()[0].held();
    let retry = record_failure(&pool, held, "daemon offline").await.unwrap();
    assert!(matches!(retry, Some(Retry::After { attempts: 1, .. })), "{retry:?}");
    assert_eq!(event_rows(&pool, lane).await, [("pending".to_owned(), 1, None)]);
    assert!(claim_batch(&pool, lane).await.unwrap().is_empty(), "backing off");

    sqlx::query(
        "UPDATE inbox_events SET next_attempt_at = now(), attempts = $2 WHERE lane_id = $1",
    )
    .bind(lane)
    .bind(MAX_ATTEMPTS - 1)
    .execute(&pool)
    .await
    .unwrap();
    let events = claim_batch(&pool, lane).await.unwrap();
    let retry = record_failure(&pool, events[0].held(), "daemon offline").await;
    assert_eq!(retry.unwrap(), Some(Retry::Dead { attempts: MAX_ATTEMPTS }));
    let rows = event_rows(&pool, lane).await;
    assert_eq!((rows[0].0.as_str(), rows[0].1), ("dead", MAX_ATTEMPTS));
}

/// Reclaim stranded events and check `lane`'s are back to pending: other tests
/// share the database and may reclaim them first, so the global count is no
/// signal.
async fn reclaim_lane(pool: &PgPool, lane: Uuid) {
    reclaim_stranded(pool).await.unwrap();
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM inbox_events WHERE lane_id = $1 AND status = 'pending'",
    )
    .bind(lane)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(pending, 2, "both stranded events are back to pending");
}

#[tokio::test]
async fn a_stranded_batch_is_retaken_whole_under_its_batch_id() {
    let Some(pool) = pool("inbox_stranded").await else { return };
    let (lane, _) = lane_with_events(&pool, "stranded", &["a", "b"]).await;
    let first = claim_batch(&pool, lane).await.unwrap();
    sqlx::query(
        "UPDATE inbox_events SET next_attempt_at = now() - interval '1 second' \
         WHERE lane_id = $1",
    )
    .bind(lane)
    .execute(&pool)
    .await
    .unwrap();
    reclaim_lane(&pool, lane).await;
    let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM inbox_lanes WHERE id = $1")
        .bind(lane)
        .fetch_one(&pool)
        .await
        .unwrap();
    insert_event(
        &pool,
        &NewEvent {
            lane_id: lane,
            user_id: owner,
            source: Source::Timer,
            source_id: None,
            body: "late",
            payload: None,
            not_before: None,
            expires_at: None,
        },
    )
    .await
    .unwrap();
    let again = claim_batch(&pool, lane).await.unwrap();
    assert_eq!(again.len(), 2, "the newcomer waits for the next batch");
    assert!(again.iter().all(|e| e.batch_id == first[0].batch_id));
}

#[tokio::test]
async fn a_queued_spawn_past_a_day_fails_and_its_events_cancel() {
    let Some(pool) = pool("inbox_queued_expiry").await else { return };
    let (old_lane, old) = lane_with_events(&pool, "queued-old", &[]).await;
    let (fresh_lane, fresh) = lane_with_events(&pool, "queued-fresh", &[]).await;
    for sid in [&old, &fresh] {
        exec(&pool, "UPDATE sessions SET status = 'queued' WHERE id = $1", sid).await;
        let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = $1")
            .bind(sid)
            .fetch_one(&pool)
            .await
            .unwrap();
        super::queued::enqueue(&pool, owner, owner, sid).await.unwrap();
    }
    exec(
        &pool,
        "UPDATE sessions SET registered_at = now() - interval '25 hours' WHERE id = $1",
        &old,
    )
    .await;

    let expired = super::queued::expire(&pool).await.unwrap();
    assert!(expired.contains(&old) && !expired.contains(&fresh), "{expired:?}");
    let (status, reason, detail): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, end_reason, end_detail FROM sessions WHERE id = $1")
            .bind(&old)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(reason.as_deref(), Some("spawn_failed"));
    assert_eq!(detail.as_deref(), Some(super::queued::EXPIRED));
    assert_eq!(event_rows(&pool, old_lane).await[0].0, "cancelled");
    assert_eq!(event_rows(&pool, fresh_lane).await[0].0, "pending");
}

#[tokio::test]
async fn cancelling_touches_only_a_queued_spawns_events() {
    let Some(pool) = pool("inbox_queued_cancel").await else { return };
    let (live_lane, live) = lane_with_events(&pool, "queued-live", &["reply"]).await;
    assert_eq!(super::queued::cancel(&pool, &live).await.unwrap(), 0);
    assert_eq!(event_rows(&pool, live_lane).await[0].0, "pending");

    exec(&pool, "UPDATE sessions SET status = 'queued' WHERE id = $1", &live).await;
    assert_eq!(super::queued::cancel(&pool, &live).await.unwrap(), 1);
    assert_eq!(event_rows(&pool, live_lane).await[0].0, "cancelled");
}

async fn age_attempts(pool: &PgPool, lane: Uuid, body: &str, attempts: i32) {
    sqlx::query("UPDATE inbox_events SET attempts = $3 WHERE lane_id = $1 AND body = $2")
        .bind(lane)
        .bind(body)
        .bind(attempts)
        .execute(pool)
        .await
        .unwrap();
}

async fn by_body(pool: &PgPool, lane: Uuid) -> Vec<(String, String, i32)> {
    sqlx::query_as(
        "SELECT body, status, attempts FROM inbox_events WHERE lane_id = $1 ORDER BY seq",
    )
    .bind(lane)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_new_event_keeps_its_own_retry_budget_beside_an_exhausted_one() {
    let Some(pool) = pool("inbox_retry_budget").await else { return };
    let (lane, session) = lane_with_events(&pool, "retry-budget", &["old", "new"]).await;
    age_attempts(&pool, lane, "old", MAX_ATTEMPTS - 1).await;
    let machine: Uuid = sqlx::query_scalar("SELECT machine_uuid FROM sessions WHERE id = $1")
        .bind(&session)
        .fetch_one(&pool)
        .await
        .unwrap();

    let events = claim_batch(&pool, lane).await.unwrap();
    assert_eq!(events.len(), 2, "both due events are delivered together");
    let held = events[0].held();
    assert!(events.iter().all(|e| e.held() == held), "one claim of one batch");
    let command = Uuid::new_v4();
    sqlx::query("UPDATE inbox_events SET command_id = $2 WHERE batch_id = $1")
        .bind(held.batch_id)
        .bind(command)
        .execute(&pool)
        .await
        .unwrap();
    let settled = settle_sent(&pool, held, &session, command).await.unwrap();
    assert_eq!(settled, None, "the reply was queued for the daemon");

    let refused = apply(&pool, machine, command, false, Some("session not running")).await;
    assert!(matches!(refused, Ok(Applied::Retried(_))), "{refused:?}");
    assert_eq!(
        by_body(&pool, lane).await,
        [
            ("old".to_owned(), "dead".to_owned(), MAX_ATTEMPTS),
            ("new".to_owned(), "pending".to_owned(), 1),
        ],
        "one transient refusal exhausts only the event that had used its budget"
    );
    let kept: Vec<Option<Uuid>> =
        event_rows(&pool, lane).await.into_iter().map(|(.., batch)| batch).collect();
    assert_eq!(kept, [Some(held.batch_id); 2], "an ambiguous retry keeps the batch identity");
}

#[tokio::test]
async fn a_retry_counts_against_each_events_own_budget() {
    let Some(pool) = pool("inbox_retry_own_budget").await else { return };
    let (lane, _) = lane_with_events(&pool, "retry-own-budget", &["old", "new"]).await;
    age_attempts(&pool, lane, "old", MAX_ATTEMPTS - 1).await;
    let events = claim_batch(&pool, lane).await.unwrap();
    assert_eq!(events.len(), 2);
    let retry = record_failure(&pool, events[0].held(), "daemon offline").await.unwrap();
    assert_eq!(retry, Some(Retry::Dead { attempts: MAX_ATTEMPTS }), "the old event died");
    assert_eq!(
        by_body(&pool, lane).await,
        [
            ("old".to_owned(), "dead".to_owned(), MAX_ATTEMPTS),
            ("new".to_owned(), "pending".to_owned(), 1),
        ]
    );
}

struct Overlap {
    lane: Uuid,
    session: String,
    stale_lane: Uuid,
    stale: Held,
}

/// Owner 1 claims the lane and a batch, stalls past both leases, and owner 2
/// takes the lane and the stranded batch over.
async fn overlap(pool: &PgPool, name: &str) -> Overlap {
    let (lane, session) = lane_with_events(pool, name, &["a", "b"]).await;
    let owner_one = claim_lanes(pool, 10, only(lane)).await.unwrap();
    assert_eq!(owner_one.len(), 1, "owner 1");
    let first = claim_batch(pool, lane).await.unwrap();
    sqlx::query("UPDATE inbox_lanes SET claimed_until = now() - interval '1 second' WHERE id = $1")
        .bind(lane)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE inbox_events SET next_attempt_at = now() - interval '1 second' \
         WHERE lane_id = $1",
    )
    .bind(lane)
    .execute(pool)
    .await
    .unwrap();
    reclaim_lane(pool, lane).await;
    let owner_two = claim_lanes(pool, 10, only(lane)).await.unwrap();
    assert_eq!(owner_two.len(), 1, "owner 2");
    assert_ne!(owner_one[0].claim_token, owner_two[0].claim_token, "a new lane generation");
    let second = claim_batch(pool, lane).await.unwrap();
    assert_eq!(second.len(), 2);
    assert!(second.iter().all(|e| e.batch_id == first[0].batch_id), "same logical batch");
    assert_ne!(second[0].claim_token, first[0].claim_token, "a new batch generation");
    Overlap {
        lane,
        session,
        stale_lane: owner_one[0].claim_token,
        stale: BatchEvent::held(&first[0]),
    }
}

async fn lease_held(pool: &PgPool, lane: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT COALESCE(claimed_until > now(), false) FROM inbox_lanes WHERE id = $1",
    )
    .bind(lane)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn still_claimed(pool: &PgPool, lane: Uuid) -> Vec<(String, i32, Option<Uuid>)> {
    event_rows(pool, lane)
        .await
        .into_iter()
        .filter(|(status, attempts, _)| status != "claimed" || *attempts != 0)
        .collect()
}

#[tokio::test]
async fn a_stale_lane_owner_cannot_release_its_successors_lease() {
    let Some(pool) = pool("inbox_stale_release").await else { return };
    let o = overlap(&pool, "stale-release").await;
    assert_eq!(release_lane(&pool, o.lane, o.stale_lane).await.unwrap(), 0);
    assert!(lease_held(&pool, o.lane).await, "owner 2 still holds the lane");
    assert!(
        claim_lanes(&pool, 10, only(o.lane)).await.unwrap().is_empty(),
        "no third owner while owner 2 works"
    );
}

#[tokio::test]
async fn a_stale_owner_cannot_mark_its_successors_batch_delivered() {
    let Some(pool) = pool("inbox_stale_delivered").await else { return };
    let o = overlap(&pool, "stale-delivered").await;
    let rows = mark_delivered(&pool, o.stale, &o.session, "reply").await.unwrap();
    assert_eq!(rows, 0, "a stale settlement touches no row");
    assert_eq!(still_claimed(&pool, o.lane).await, [], "owner 2's batch is intact");
}

#[tokio::test]
async fn a_stale_owner_cannot_retry_or_defer_its_successors_batch() {
    let Some(pool) = pool("inbox_stale_retry").await else { return };
    let o = overlap(&pool, "stale-retry").await;
    assert_eq!(record_failure(&pool, o.stale, "stale owner failed").await.unwrap(), None);
    assert_eq!(still_claimed(&pool, o.lane).await, [], "a stale retry leaves owner 2's batch");
    assert_eq!(defer(&pool, o.stale).await.unwrap(), 0);
    assert_eq!(still_claimed(&pool, o.lane).await, [], "a stale skip leaves owner 2's batch");
}

#[tokio::test]
async fn a_stale_owner_cannot_settle_its_successors_reply() {
    let Some(pool) = pool("inbox_stale_settle").await else { return };
    let o = overlap(&pool, "stale-settle").await;
    let stale_command = Uuid::new_v4();
    settle_sent(&pool, o.stale, &o.session, stale_command).await.unwrap();
    assert_eq!(still_claimed(&pool, o.lane).await, [], "owner 2's batch is still its to settle");
}
