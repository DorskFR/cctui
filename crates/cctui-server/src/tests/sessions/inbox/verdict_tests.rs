use cctui_proto::adapter::{AdapterCommand, AdapterEvent};
use cctui_proto::ws::DaemonFrameDown;
use cctui_server_kernel::context::KernelContext;
use cctui_server_sessions::routes::daemon::events::relay::on_relay_event;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;

use super::Source;
use super::claim::LaneFilter;
use super::deliver::deliver_due;
use super::store::{NewEvent, insert_event, session_lane};
use super::verdict::{REFUSED, UNCONFIRMED, mark_unconfirmed};
use crate::state::AppState;

async fn replica(name: &str) -> Option<AppState> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    Some(AppState::for_test(pool))
}

struct Fixture {
    state: AppState,
    owner: Uuid,
    machine: Uuid,
    session: String,
    lane: Uuid,
    daemon: Receiver<DaemonFrameDown>,
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    status: String,
    verdict: Option<String>,
    attempts: i32,
    last_error: Option<String>,
}

impl Fixture {
    async fn seed(name: &str) -> Option<Self> {
        Some(Self::on(replica(name).await?).await)
    }

    async fn on(state: AppState) -> Self {
        let pool = state.pool.clone();
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(owner)
            .bind(format!("verdict-{owner}"))
            .bind(format!("hv-{owner}"))
            .execute(&pool)
            .await
            .unwrap();
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(owner)
            .bind(format!("mkv-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        let session = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, tempo) VALUES ($1, $2, $3, $4, '/w', 'inactive', 'claude-code', 'idle')",
        )
        .bind(&session)
        .bind(machine.to_string())
        .bind(machine)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
        let lane = session_lane(&pool, owner, &session).await.unwrap();
        insert_event(
            &pool,
            &NewEvent {
                lane_id: lane,
                user_id: owner,
                source: Source::N8n,
                source_id: Some(&Uuid::new_v4().to_string()),
                body: "ticket moved",
                payload: None,
                not_before: None,
                expires_at: None,
            },
        )
        .await
        .unwrap();
        let (tx, daemon) = tokio::sync::mpsc::channel(8);
        state.bus.register_daemon(machine, Uuid::new_v4(), tx);
        Self { state, owner, machine, session, lane, daemon }
    }

    async fn deliver(&self) {
        deliver_due(&self.state, 1, LaneFilter { lane: Some(self.lane), machine: None }).await;
    }

    fn handed(&mut self) -> Option<(Uuid, Uuid)> {
        let Ok(DaemonFrameDown::Command { command, .. }) = self.daemon.try_recv() else {
            return None;
        };
        match *command {
            AdapterCommand::Reply { command_id, turn_id, .. } => command_id.zip(turn_id),
            _ => None,
        }
    }

    async fn row(&self) -> Row {
        let (status, verdict, attempts, last_error) = sqlx::query_as(
            "SELECT status, delivery_verdict, attempts, last_error FROM inbox_events \
             WHERE lane_id = $1",
        )
        .bind(self.lane)
        .fetch_one(&self.state.pool)
        .await
        .unwrap();
        Row { status, verdict, attempts, last_error }
    }

    async fn verdict_on(&self, replica: &AppState, command_id: Uuid, ok: bool) {
        let error = (!ok).then(|| "adapter claude-code is not running on this machine".to_owned());
        let event = AdapterEvent::CommandResult { command_id, ok, error };
        on_relay_event(replica, self.machine, self.owner, event).await;
        if ok {
            self.write_receipt(command_id).await;
            mark_unconfirmed(&replica.pool).await.unwrap();
        }
    }

    async fn write_receipt(&self, command: Uuid) {
        sqlx::query(
            "INSERT INTO stream_events (session_id, event_type, payload, turn_id) \
             SELECT $1, 'message', jsonb_build_object('role', 'user', 'text', \
                    '[cctui-inbox-receipt ' || command_id::text || ']'), batch_id \
             FROM inbox_events WHERE lane_id = $2 AND command_id = $3",
        )
        .bind(&self.session)
        .bind(self.lane)
        .bind(command)
        .execute(&self.state.pool)
        .await
        .unwrap();
    }

    async fn exec(&self, sql: &'static str) {
        sqlx::query(sql).bind(self.lane).execute(&self.state.pool).await.unwrap();
    }

    async fn turn_claimed(&self, turn: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM dispatched_turns WHERE session_id = $1 AND turn_id = $2)",
        )
        .bind(&self.session)
        .bind(turn)
        .fetch_one(&self.state.pool)
        .await
        .unwrap()
    }
}

const DUE_NOW: &str = "UPDATE inbox_events SET next_attempt_at = now() WHERE lane_id = $1";

#[tokio::test]
async fn successful_non_inbox_command_acknowledgement_is_ignored() {
    use super::verdict::{Applied, apply};

    let Some(lane) = Fixture::seed("inbox_verdict_unrelated_ack").await else { return };
    let launch_command = Uuid::new_v4();
    assert_eq!(
        apply(&lane.state.pool, lane.machine, launch_command, true, None).await.unwrap(),
        Applied::Unknown,
    );
    let row = lane.row().await;
    assert_eq!((row.status.as_str(), row.verdict, row.attempts), ("pending", None, 0));
}

#[tokio::test]
async fn an_idle_working_session_receives_its_due_timer_once() {
    let Some(mut lane) = Fixture::seed("inbox_finished_turn_wake").await else { return };
    lane.exec(
        "UPDATE inbox_events e SET source = 'timer', parent_session_id = l.session_id
         FROM inbox_lanes l WHERE e.lane_id = l.id AND l.id = $1",
    )
    .await;
    let pool = &lane.state.pool;
    sqlx::query("UPDATE sessions SET agent_state = 'working' WHERE id = $1")
        .bind(&lane.session)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload)
         VALUES ($1, 'tool_use', '{\"type\":\"tool_result\"}')",
    )
    .bind(&lane.session)
    .execute(pool)
    .await
    .unwrap();
    lane.deliver().await;
    assert!(lane.handed().is_none(), "an idle sample between tools is not a turn end");

    sqlx::query(
        "INSERT INTO stream_events (session_id, event_type, payload)
         VALUES ($1, 'message', '{\"role\":\"turn_annotation\",\"annotation\":\"turn_duration\"}')",
    )
    .bind(&lane.session)
    .execute(&lane.state.pool)
    .await
    .unwrap();
    lane.deliver().await;
    let (command, _) = lane.handed().expect("the wake reached the daemon");
    lane.verdict_on(&lane.state, command, true).await;
    lane.deliver().await;

    assert!(lane.handed().is_none(), "the delivered wake is not sent again");
    let row = lane.row().await;
    assert_eq!((row.status.as_str(), row.attempts), ("delivered", 0));
}

#[tokio::test]
async fn a_refused_reply_goes_back_to_retry_and_releases_its_turn() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_refused").await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");
    assert_eq!(lane.row().await.verdict.as_deref(), Some("awaiting"));
    assert!(lane.turn_claimed(turn).await);

    lane.verdict_on(&lane.state, command, false).await;
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict, row.attempts),
        ("pending", None, 1),
        "a refused reply is a failed attempt, not a delivery"
    );
    assert_eq!(
        row.last_error.as_deref(),
        Some("adapter claude-code is not running on this machine")
    );
    assert!(!lane.turn_claimed(turn).await, "the dedupe claim is released");

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let (again, same_turn) = lane.handed().expect("the retry is dispatched, not deduped");
    assert_eq!(same_turn, turn, "the retry keeps its turn");
    assert_ne!(again, command);
    assert_eq!(lane.row().await.verdict.as_deref(), Some("awaiting"));
}

/// A message sent from the page belongs to no inbox batch. Refused by the daemon, its retry under
/// the same turn has to be dispatched, not acked as a duplicate.
#[tokio::test]
async fn a_refused_message_of_a_client_releases_its_turn() {
    use cctui_server_sessions::turn_dedupe::{Claim, claim, confirm};
    let Some(lane) = Fixture::seed("client_verdict_refused").await else { return };
    let (turn, command) = (Uuid::new_v4(), Uuid::new_v4());
    let pool = &lane.state.pool;
    let Claim::Granted { token } = claim(pool, &lane.session, turn).await.unwrap() else {
        panic!("a new turn is granted");
    };
    confirm(pool, &lane.session, turn, token, command).await.unwrap();
    assert!(lane.turn_claimed(turn).await);

    lane.verdict_on(&lane.state, command, false).await;
    assert!(!lane.turn_claimed(turn).await, "the retry reaches the daemon");
}

#[tokio::test]
async fn a_reply_with_no_verdict_is_marked_unconfirmed_and_not_resent() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_unconfirmed").await else { return };
    lane.deliver().await;
    let (command, _) = lane.handed().expect("the reply reached the daemon");

    mark_unconfirmed(&lane.state.pool).await.unwrap();
    assert_eq!(lane.row().await.verdict.as_deref(), Some("awaiting"), "inside the bound");

    lane.exec(
        "UPDATE inbox_events SET delivered_at = now() - interval '11 minutes' WHERE lane_id = $1",
    )
    .await;
    mark_unconfirmed(&lane.state.pool).await.unwrap();
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict.as_deref(), row.last_error.as_deref()),
        ("delivered", Some("unconfirmed"), Some(UNCONFIRMED))
    );

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    assert!(lane.handed().is_none(), "an unconfirmed reply is never resent");
    assert_eq!(lane.row().await.verdict.as_deref(), Some("unconfirmed"));

    lane.verdict_on(&lane.state, command, true).await;
    let row = lane.row().await;
    assert_eq!((row.verdict.as_deref(), row.last_error), (Some("confirmed"), None));
}

#[tokio::test]
async fn an_inbox_reply_with_a_lost_harness_response_is_never_retried() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_response_lost").await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");
    let event = AdapterEvent::CommandResult {
        command_id: command,
        ok: false,
        error: Some("unexpected EOF reading a submitted reply".to_owned()),
    };
    on_relay_event(&lane.state, lane.machine, lane.owner, event).await;

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    assert!(lane.handed().is_none());
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict.as_deref(), row.attempts),
        ("delivered", Some("awaiting"), 0)
    );
    assert!(lane.turn_claimed(turn).await);
}

#[tokio::test]
async fn a_refusal_survives_a_crash_before_the_batch_is_settled() {
    cctui_server_kernel::test_support::with_isolated_database(
        "inbox_reclaim_refused",
        |pool| async {
            crate::db::migrate(&pool, false).await.unwrap();
            reclaim_refusal(Fixture::on(AppState::for_test(pool)).await).await;
        },
    )
    .await;
}

async fn reclaim_refusal(mut lane: Fixture) {
    let events = super::claim::claim_batch(&lane.state.pool, lane.lane).await.unwrap();
    let batch = events[0].held();
    let reply = super::verdict::Reply { text: "hi".into(), ask_picks: None };
    let (command, sent) = super::verdict::dispatch(&lane.state, &lane.session, batch, reply).await;
    sent.unwrap();
    let (_, turn) = lane.handed().expect("the reply was first sent");
    sqlx::query("INSERT INTO dispatched_turns (session_id, turn_id, command_id, claim_token) VALUES ($1,$2,$3,$3)")
        .bind(&lane.session).bind(turn).bind(command).execute(&lane.state.pool).await.unwrap();
    lane.exec(
        "UPDATE inbox_events SET next_attempt_at = now() - interval '1 minute' WHERE lane_id = $1",
    )
    .await;
    let pool = lane.state.pool.clone();
    let mut relay = pool.begin().await.unwrap();
    sqlx::query("UPDATE inbox_events SET delivery_verdict = 'refused' WHERE command_id = $1")
        .bind(command)
        .execute(&mut *relay)
        .await
        .unwrap();
    let sweeper_pool = pool.clone();
    let sweep = tokio::spawn(async move { super::claim::reclaim_stranded(&sweeper_pool).await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE '%WITH expired AS MATERIALIZED%')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if waiting {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the sweep must wait for the in-flight verdict");
    relay.commit().await.unwrap();
    assert_eq!(sweep.await.unwrap().unwrap(), 1);
    assert!(!lane.turn_claimed(turn).await);
    lane.deliver().await;
    let (again, retry_turn) = lane.handed().expect("the refused batch was retried");
    assert_ne!(again, command);
    assert_eq!(retry_turn, turn);
}

#[tokio::test]
async fn a_dispatched_batch_survives_a_crash_before_settling() {
    let Some(mut lane) = Fixture::seed("inbox_reclaim_sent").await else { return };
    let pool = &lane.state.pool;
    let events = super::claim::claim_batch(pool, lane.lane).await.unwrap();
    let batch = events[0].held();
    let reply = super::verdict::Reply { text: "hi".into(), ask_picks: None };
    let (command, sent) = super::verdict::dispatch(&lane.state, &lane.session, batch, reply).await;
    sent.unwrap();
    assert_eq!(lane.handed().map(|(command, _)| command), Some(command));

    let positive = AdapterEvent::CommandResult { command_id: command, ok: true, error: None };
    on_relay_event(&lane.state, lane.machine, lane.owner, positive).await;
    lane.exec(
        "UPDATE inbox_events SET next_attempt_at = now() - interval '1 minute' WHERE lane_id = $1",
    )
    .await;
    super::claim::reclaim_stranded(&lane.state.pool).await.unwrap();
    lane.deliver().await;
    assert!(lane.handed().is_none());
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict.as_deref(), row.attempts),
        ("delivered", Some("unconfirmed"), 0)
    );

    lane.write_receipt(command).await;
    mark_unconfirmed(&lane.state.pool).await.unwrap();
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));
}

#[tokio::test]
async fn an_accepted_reply_is_confirmed_delivered() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_accepted").await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");

    lane.verdict_on(&lane.state, command, true).await;
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.verdict.as_deref(), row.attempts),
        ("delivered", Some("confirmed"), 0)
    );
    assert!(lane.turn_claimed(turn).await, "a delivered turn stays deduped");

    lane.exec(
        "UPDATE inbox_events SET delivered_at = now() - interval '1 hour' WHERE lane_id = $1",
    )
    .await;
    mark_unconfirmed(&lane.state.pool).await.unwrap();
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));

    let stranger = Uuid::new_v4();
    let event = AdapterEvent::CommandResult { command_id: command, ok: false, error: None };
    on_relay_event(&lane.state, stranger, lane.owner, event).await;
    assert_eq!(lane.row().await.status, "delivered", "another machine cannot reopen it");
}

#[tokio::test]
async fn a_verdict_landing_on_another_replica_settles_the_row() {
    let name = "inbox_verdict_other_replica";
    let Some(mut lane) = Fixture::seed(name).await else { return };
    let Some(other) = replica(name).await else { return };
    lane.deliver().await;
    let (command, turn) = lane.handed().expect("the reply reached the daemon");

    lane.verdict_on(&other, command, false).await;
    let row = lane.row().await;
    assert_eq!((row.status.as_str(), row.attempts), ("pending", 1));
    assert!(!lane.turn_claimed(turn).await);
    assert!(
        lane.state.pending_commands().contains_key(&command),
        "the sending replica's memory played no part"
    );

    lane.exec(DUE_NOW).await;
    lane.deliver().await;
    let (again, _) = lane.handed().expect("redelivered");
    lane.verdict_on(&other, again, true).await;
    assert_eq!(lane.row().await.verdict.as_deref(), Some("confirmed"));
}

#[tokio::test]
async fn a_refusal_that_beats_the_settle_still_sends_the_batch_back() {
    let Some(lane) = Fixture::seed("inbox_verdict_before_settle").await else { return };
    let pool = &lane.state.pool;
    let events = super::claim::claim_batch(pool, lane.lane).await.unwrap();
    let batch = events[0].held();
    let reply = super::verdict::Reply { text: "hi".into(), ask_picks: None };
    let (command, sent) = super::verdict::dispatch(&lane.state, &lane.session, batch, reply).await;
    sent.unwrap();

    lane.verdict_on(&lane.state, command, false).await;
    assert_eq!(lane.row().await.verdict.as_deref(), Some("refused"));

    let retry = super::verdict::settle_sent(pool, batch, &lane.session, command).await.unwrap();
    assert!(retry.is_some());
    let row = lane.row().await;
    assert_eq!(
        (row.status.as_str(), row.attempts, row.last_error.as_deref()),
        ("pending", 1, Some(REFUSED))
    );
}

#[tokio::test]
async fn the_owner_hears_of_a_batch_the_daemon_refused_for_the_last_time() {
    let Some(mut lane) = Fixture::seed("inbox_verdict_dead_notice").await else { return };
    lane.exec("UPDATE inbox_events SET attempts = 10 WHERE lane_id = $1").await;
    lane.deliver().await;
    let (command, _) = lane.handed().expect("the reply reached the daemon");

    lane.verdict_on(&lane.state, command, false).await;

    assert_eq!(lane.row().await.status, "dead");
    let mut bodies: Vec<String> = Vec::new();
    for _ in 0..100 {
        bodies = sqlx::query_scalar(
            "SELECT body FROM notifications WHERE user_id = $1 AND kind = 'inbox_stuck'",
        )
        .bind(lane.owner)
        .fetch_all(&lane.state.pool)
        .await
        .unwrap();
        if !bodies.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        matches!(&bodies[..], [one] if one.contains("adapter claude-code is not running on this machine")),
        "{bodies:?}"
    );
}
