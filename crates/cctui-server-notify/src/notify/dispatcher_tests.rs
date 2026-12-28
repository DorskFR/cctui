use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use tokio::sync::{Semaphore, watch};
use uuid::Uuid;

use super::super::channel::{
    Capabilities, Channel, Channels, Endpoint, ProviderRef, Rendered, SendError,
};
use super::super::store::{Edge, NewNotification, Routing, emit, transition};
use super::{CONCURRENCY, run};

const STUB: &str = "stalled";

async fn db(name: &str) -> Option<PgPool> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(u32::try_from(CONCURRENCY).unwrap() + 2)
        .connect(&url)
        .await
        .expect("connect test db");
    Some(pool)
}

async fn user(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(format!("dispatch-{id}"))
        .bind(format!("dispatch-key-{id}"))
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn drop_user(pool: &PgPool, id: Uuid) {
    sqlx::query("DELETE FROM users WHERE id = $1").bind(id).execute(pool).await.unwrap();
}

async fn fan_out(pool: &PgPool, user: Uuid, rows: usize) -> (Uuid, Vec<Uuid>) {
    let id = emit(pool, Routing::default(), NewNotification::new(user, "test", "t".into()))
        .await
        .unwrap()
        .id;
    sqlx::query("DELETE FROM notification_deliveries WHERE notification_id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    let mut deliveries = Vec::with_capacity(rows);
    for _ in 0..rows {
        let d: Uuid = sqlx::query_scalar(
            "WITH e AS (INSERT INTO notification_endpoints (user_id, channel, config) \
                        VALUES ($2, $3, '{}') RETURNING id) \
             INSERT INTO notification_deliveries (notification_id, channel, endpoint_id, op) \
             SELECT $1, $3, e.id, 'send' FROM e RETURNING id",
        )
        .bind(id)
        .bind(user)
        .bind(STUB)
        .fetch_one(pool)
        .await
        .unwrap();
        deliveries.push(d);
    }
    (id, deliveries)
}

struct Stalled {
    hold: usize,
    gate: Semaphore,
    started: watch::Sender<usize>,
    sends: Mutex<Vec<Uuid>>,
}

impl Stalled {
    fn new(hold: usize) -> Arc<Self> {
        Arc::new(Self {
            hold,
            gate: Semaphore::new(0),
            started: watch::Sender::new(0),
            sends: Mutex::default(),
        })
    }

    fn channels(self: &Arc<Self>) -> Channels {
        let mut channels = Channels::default();
        channels.add(self.clone());
        channels
    }

    fn sends(&self) -> Vec<Uuid> {
        self.sends.lock().unwrap().clone()
    }

    async fn wait_started(&self, n: usize) {
        let mut rx = self.started.subscribe();
        tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|started| *started >= n))
            .await
            .expect("sends never started")
            .unwrap();
    }

    fn release(&self) {
        self.gate.add_permits(Semaphore::MAX_PERMITS / 2);
    }
}

#[async_trait::async_trait]
impl Channel for Stalled {
    fn id(&self) -> &'static str {
        STUB
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { update: true, retract: true, ..Capabilities::default() }
    }

    fn call_timeout(&self) -> Duration {
        Duration::from_mins(1)
    }

    async fn send(&self, n: &Rendered, _: &Endpoint) -> Result<ProviderRef, SendError> {
        let started = {
            let mut sends = self.sends.lock().unwrap();
            sends.push(n.delivery_id);
            sends.len()
        };
        self.started.send_replace(started);
        if started <= self.hold {
            self.gate.acquire().await.unwrap().forget();
        }
        Ok(ProviderRef(json!({ "id": n.delivery_id, "send": started })))
    }

    async fn update(&self, _: &Rendered, _: &Endpoint, _: &ProviderRef) -> Result<(), SendError> {
        Ok(())
    }

    async fn retract(&self, _: &Endpoint, _: &ProviderRef) -> Result<(), SendError> {
        Ok(())
    }
}

fn dispatch(pool: &PgPool, stub: &Arc<Stalled>, id: Uuid) -> tokio::task::JoinHandle<()> {
    let (pool, channels) = (pool.clone(), stub.channels());
    tokio::spawn(async move { run(&pool, &channels, Some(id)).await })
}

async fn op_and_state(pool: &PgPool, id: Uuid) -> (Option<String>, String) {
    sqlx::query_as("SELECT op, state FROM notification_deliveries WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_delivery_cancelled_while_waiting_for_a_send_slot_is_never_sent() {
    let Some(pool) = db("notify_dispatch_cancel_waiting").await else { return };
    let u = user(&pool).await;
    let (id, rows) = fan_out(&pool, u, CONCURRENCY + 1).await;
    let stub = Stalled::new(CONCURRENCY);
    let first = dispatch(&pool, &stub, id);
    stub.wait_started(CONCURRENCY).await;

    transition(&pool, id, Edge::Dismiss).await.unwrap().unwrap();
    stub.release();
    first.await.unwrap();

    let sent = stub.sends();
    assert_eq!(sent.len(), CONCURRENCY, "a delivery cancelled before its send began was sent");
    let tail: Vec<Uuid> = rows.into_iter().filter(|d| !sent.contains(d)).collect();
    assert_eq!(tail.len(), 1);
    assert_eq!(op_and_state(&pool, tail[0]).await, (None, "cancelled".to_owned()));
    drop_user(&pool, u).await;
}

#[tokio::test]
async fn each_delivery_is_sent_once_when_a_batch_outlasts_its_lease() {
    let Some(pool) = db("notify_dispatch_lease_overrun").await else { return };
    let Some(replica) = db("notify_dispatch_lease_overrun").await else { return };
    let u = user(&pool).await;
    let (id, rows) = fan_out(&pool, u, CONCURRENCY + 1).await;
    let stub = Stalled::new(CONCURRENCY);
    let first = dispatch(&pool, &stub, id);
    stub.wait_started(CONCURRENCY).await;

    sqlx::query(
        "UPDATE notification_deliveries SET next_attempt_at = now() - interval '1 second' \
         WHERE notification_id = $1 AND NOT (id = ANY($2))",
    )
    .bind(id)
    .bind(stub.sends())
    .execute(&pool)
    .await
    .unwrap();
    run(&replica, &stub.channels(), Some(id)).await;
    stub.release();
    first.await.unwrap();

    let sent = stub.sends();
    let per_row: Vec<usize> =
        rows.iter().map(|d| sent.iter().filter(|s| *s == d).count()).collect();
    assert_eq!(per_row, vec![1; rows.len()], "a delivery was sent by both dispatchers");
    drop_user(&pool, u).await;
}

#[tokio::test]
async fn the_push_of_a_prompt_waits_for_its_machine() {
    let Some(pool) = db("notify_dispatch_machine_away").await else { return };
    let (u, sid) = cctui_server_kernel::test_support::seed_session(&pool, "machine-away").await;
    let about = async |kind: &str| {
        let (id, _) = fan_out(&pool, u, 1).await;
        sqlx::query("UPDATE notifications SET session_id = $1, kind = $2 WHERE id = $3")
            .bind(&sid)
            .bind(kind)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        id
    };
    let session = async |status: &str, end_reason: Option<&str>| {
        sqlx::query("UPDATE sessions SET status = $2, end_reason = $3 WHERE id = $1")
            .bind(&sid)
            .bind(status)
            .bind(end_reason)
            .execute(&pool)
            .await
            .unwrap();
    };
    let (prompt, news) = (about("needs_input").await, about("approval").await);
    let stub = Stalled::new(0);
    for away in ["daemon_lost", "machine_offline"] {
        session("ended", Some(away)).await;
        run(&pool, &stub.channels(), Some(prompt)).await;
        assert!(stub.sends().is_empty(), "{away}");
    }
    run(&pool, &stub.channels(), Some(news)).await;
    assert_eq!(stub.sends().len(), 1, "other notices go out as before");
    session("active", None).await;
    run(&pool, &stub.channels(), Some(prompt)).await;
    assert_eq!(stub.sends().len(), 2, "it goes out once the machine is back");
}

type Settled = (String, Option<String>, String, Option<serde_json::Value>, String);

async fn settled(pool: &PgPool, id: Uuid) -> Settled {
    sqlx::query_as(
        "SELECT d.xmin::text, d.op, d.state, d.provider_ref, e.xmin::text \
         FROM notification_deliveries d JOIN notification_endpoints e ON e.id = d.endpoint_id \
         WHERE d.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_send_held_past_its_lease_settles_nothing_once_another_dispatcher_took_over() {
    let Some(pool) = db("notify_dispatch_fenced_settle").await else { return };
    let Some(replica) = db("notify_dispatch_fenced_settle").await else { return };
    let u = user(&pool).await;
    let (id, rows) = fan_out(&pool, u, 1).await;
    let stub = Stalled::new(1);
    let first = dispatch(&pool, &stub, id);
    stub.wait_started(1).await;

    sqlx::query(
        "UPDATE notification_deliveries SET next_attempt_at = now() - interval '1 second' \
         WHERE id = $1",
    )
    .bind(rows[0])
    .execute(&pool)
    .await
    .unwrap();
    run(&replica, &stub.channels(), Some(id)).await;
    let taken_over = settled(&pool, rows[0]).await;
    stub.release();
    first.await.unwrap();
    let after = settled(&pool, rows[0]).await;

    assert_eq!(stub.sends(), vec![rows[0]; 2], "the second dispatcher sent while the first held");
    assert_eq!(taken_over.2, "sent");
    assert_eq!(taken_over.3, Some(json!({ "id": rows[0], "send": 2 })));
    assert_eq!(after, taken_over, "the first owner's settlement changed a row");
    drop_user(&pool, u).await;
}

#[test]
fn a_brief_notice_names_its_session_and_no_secret() {
    assert_eq!(super::where_to(Some("garden plan")), "garden plan\nTap to open the session.");
    assert_eq!(super::where_to(None), "Tap to open cctui.");
    let secret = format!("ghp_{}", "a1B2c3D4e5F6".repeat(3));
    assert!(!super::where_to(Some(&secret)).contains(&secret));
}
