use std::time::Duration;

use cctui_proto::adapter::AdapterCommand;
use cctui_proto::ws::DaemonFrameDown;
use tokio::sync::mpsc::{Receiver, channel};
use uuid::Uuid;

use super::Source;
use super::claim::LaneFilter;
use super::deliver::{deliver_due, deliver_due_within};
use super::store::{NewEvent, insert_event, session_lane};
use crate::state::AppState;

const HEALTHY_WITHIN: Duration = Duration::from_secs(10);
const PASS_WITHIN: Duration = Duration::from_secs(30);

struct Destination {
    lane: Uuid,
    daemon: Receiver<DaemonFrameDown>,
}

struct Fixture {
    state: AppState,
    owner: Uuid,
    machine: Uuid,
    stalled: Destination,
    healthy: Destination,
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    status: String,
    batch_id: Option<Uuid>,
    attempts: i32,
}

fn filler() -> DaemonFrameDown {
    DaemonFrameDown::Command {
        adapter_id: "claude-code".into(),
        command: Box::new(AdapterCommand::Rename { local_id: "other".into(), name: "x".into() }),
        trace: None,
    }
}

fn reply_turn(frame: &DaemonFrameDown) -> Option<Uuid> {
    let DaemonFrameDown::Command { command, .. } = frame else { return None };
    match **command {
        AdapterCommand::Reply { turn_id, .. } => turn_id,
        _ => None,
    }
}

impl Fixture {
    async fn seed(name: &str) -> Option<Self> {
        let url = cctui_server_kernel::test_support::db_url(name)?;
        let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
        let state = AppState::for_test(pool.clone());
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(owner)
            .bind(format!("slow-daemon-{owner}"))
            .bind(format!("hs-{owner}"))
            .execute(&pool)
            .await
            .unwrap();
        let machine = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $3)")
            .bind(machine)
            .bind(owner)
            .bind(format!("mks-{machine}"))
            .execute(&pool)
            .await
            .unwrap();
        let fixture = Self {
            stalled: Self::destination(&state, owner, machine, 1).await,
            healthy: Self::destination(&state, owner, machine, 8).await,
            state,
            owner,
            machine,
        };
        fixture.enqueue(fixture.stalled.lane, "for the stalled daemon").await;
        fixture.enqueue(fixture.healthy.lane, "for the healthy daemon").await;
        Some(fixture)
    }

    async fn destination(
        state: &AppState,
        owner: Uuid,
        machine: Uuid,
        capacity: usize,
    ) -> Destination {
        let session = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir, status, \
             adapter_id, tempo) VALUES ($1, $2, $3, $4, '/w', 'inactive', 'claude-code', 'idle')",
        )
        .bind(&session)
        .bind(machine.to_string())
        .bind(machine)
        .bind(owner)
        .execute(&state.pool)
        .await
        .unwrap();
        let lane = session_lane(&state.pool, owner, &session).await.unwrap();
        let (tx, daemon) = channel(capacity);
        if capacity == 1 {
            tx.try_send(filler()).unwrap();
        }
        let conn = Uuid::new_v4();
        state.bus.register_daemon(machine, conn, tx);
        state.bus.bind_session_conn(&session, conn);
        Destination { lane, daemon }
    }

    async fn enqueue(&self, lane: Uuid, body: &str) {
        insert_event(
            &self.state.pool,
            &NewEvent {
                lane_id: lane,
                user_id: self.owner,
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

    fn pass(&self) -> tokio::task::JoinHandle<()> {
        let state = self.state.clone();
        let machine = self.machine;
        tokio::spawn(async move {
            deliver_due(&state, 50, LaneFilter { lane: None, machine: Some(machine) }).await;
        })
    }

    async fn pass_within(&self, wait: Duration) {
        let filter = LaneFilter { lane: None, machine: Some(self.machine) };
        deliver_due_within(&self.state, 50, filter, wait).await;
    }

    async fn lease_held(&self, lane: Uuid) -> bool {
        sqlx::query_scalar(
            "SELECT COALESCE(claimed_until > now(), false) FROM inbox_lanes WHERE id = $1",
        )
        .bind(lane)
        .fetch_one(&self.state.pool)
        .await
        .unwrap()
    }

    async fn rows(&self, lane: Uuid) -> Vec<Row> {
        let rows: Vec<(String, Option<Uuid>, i32)> = sqlx::query_as(
            "SELECT status, batch_id, attempts FROM inbox_events WHERE lane_id = $1 ORDER BY seq",
        )
        .bind(lane)
        .fetch_all(&self.state.pool)
        .await
        .unwrap();
        rows.into_iter()
            .map(|(status, batch_id, attempts)| Row { status, batch_id, attempts })
            .collect()
    }

    async fn due_now(&self, lane: Uuid) {
        sqlx::query("UPDATE inbox_events SET next_attempt_at = now() WHERE lane_id = $1")
            .bind(lane)
            .execute(&self.state.pool)
            .await
            .unwrap();
    }
}

async fn next_turn(daemon: &mut Receiver<DaemonFrameDown>) -> Uuid {
    let frame = tokio::time::timeout(HEALTHY_WITHIN, daemon.recv())
        .await
        .expect("a draining daemon gets its batch within the bound")
        .expect("the daemon channel is open");
    reply_turn(&frame).expect("an inbox reply carrying its batch as the turn")
}

#[tokio::test]
async fn a_daemon_that_stopped_draining_does_not_hold_back_the_others() {
    let Some(mut fx) = Fixture::seed("inbox_slow_daemon_isolated").await else { return };

    let first = fx.pass();
    let first_turn = next_turn(&mut fx.healthy.daemon).await;
    tokio::time::timeout(PASS_WITHIN, first)
        .await
        .expect("a sweep pass must finish while one destination is stalled")
        .unwrap();

    fx.enqueue(fx.healthy.lane, "a later batch").await;
    let second = fx.pass();
    let later_turn = next_turn(&mut fx.healthy.daemon).await;
    assert_ne!(later_turn, first_turn, "the later batch is its own turn");
    tokio::time::timeout(PASS_WITHIN, second).await.expect("the next pass finishes").unwrap();

    let held = fx.rows(fx.stalled.lane).await;
    let [row] = held.as_slice() else { panic!("one stalled event, got {held:?}") };
    assert_eq!(row.status, "pending", "the stalled batch waits for a retry, not dead-lettered");
    assert!(row.attempts <= 1, "{row:?}");
    let kept = row.batch_id.expect("the stalled batch keeps its delivery identity");

    assert!(matches!(fx.stalled.daemon.try_recv(), Ok(ref frame) if reply_turn(frame).is_none()));
    assert!(fx.stalled.daemon.try_recv().is_err(), "nothing queued behind the stall");

    fx.due_now(fx.stalled.lane).await;
    let retry = fx.pass();
    assert_eq!(next_turn(&mut fx.stalled.daemon).await, kept, "the retry keeps its batch");
    tokio::time::timeout(PASS_WITHIN, retry).await.expect("the retry pass finishes").unwrap();
    assert!(fx.stalled.daemon.try_recv().is_err(), "the stalled batch is sent once");
    assert_eq!(fx.rows(fx.stalled.lane).await[0].status, "delivered");
}

#[tokio::test]
async fn a_pass_ends_without_waiting_for_a_lane_still_delivering() {
    let Some(mut fx) = Fixture::seed("inbox_slow_lane_detached").await else { return };
    let wait = Duration::from_secs(1);

    let started = tokio::time::Instant::now();
    tokio::time::timeout(PASS_WITHIN, fx.pass_within(wait)).await.expect("the pass ends");
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "the pass waited for the stalled send: {:?}",
        started.elapsed()
    );
    next_turn(&mut fx.healthy.daemon).await;

    let in_flight = fx.rows(fx.stalled.lane).await;
    assert_eq!(in_flight[0].status, "claimed", "the stalled lane is still delivering");
    let batch = in_flight[0].batch_id.expect("the in-flight batch has its identity");
    assert!(fx.lease_held(fx.stalled.lane).await, "the detached lane keeps its claim");

    fx.enqueue(fx.healthy.lane, "a later batch").await;
    tokio::time::timeout(PASS_WITHIN, fx.pass_within(wait)).await.expect("the next pass ends");
    next_turn(&mut fx.healthy.daemon).await;
    assert!(fx.lease_held(fx.stalled.lane).await, "the next pass did not take the stalled lane");
    assert_eq!(fx.rows(fx.stalled.lane).await[0].status, "claimed");

    let settled = tokio::time::timeout(PASS_WITHIN, async {
        loop {
            let rows = fx.rows(fx.stalled.lane).await;
            if rows[0].status != "claimed" {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the detached lane settles on its own");
    assert_eq!(
        settled,
        [Row { status: "pending".into(), batch_id: Some(batch), attempts: 1 }],
        "the detached lane settles once, keeping its batch"
    );
    assert!(!fx.lease_held(fx.stalled.lane).await, "and releases its claim");
}
