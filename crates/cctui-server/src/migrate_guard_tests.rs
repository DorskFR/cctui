use std::time::Duration;

use cctui_server_kernel::test_support::with_isolated_database;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};

use super::{Blocked, Guard, Peer, Probes, application_name, other_servers, pending};

const SETTLE: Duration = Duration::from_millis(300);
const PROMPT: Duration = Duration::from_secs(5);

fn guard() -> Guard {
    Guard {
        known: crate::db::known_streams(true),
        proceed_anyway: false,
        poll: Duration::from_millis(50),
    }
}

/// The isolated pool is unlabelled, like an older server: closed here so only
/// the connections a test opens count.
async fn ours(isolated: PgPool) -> (PgPool, PgConnectOptions) {
    let base = (*isolated.connect_options()).clone();
    isolated.close().await;
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(base.clone().application_name(&application_name()))
        .await
        .unwrap();
    (pool, base)
}

async fn connect_as(base: &PgConnectOptions, name: Option<&str>) -> PgConnection {
    let options = name.map_or_else(|| base.clone(), |n| base.clone().application_name(n));
    PgConnection::connect_with(&options).await.unwrap()
}

#[tokio::test]
async fn older_server_blocks_pending_migrations_until_it_leaves() {
    with_isolated_database("guard_older_server_blocks", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        let unlabelled = connect_as(&base, None).await;
        let labelled_older = connect_as(&base, Some("cctui-server/0.0.1")).await;
        let guard = guard();
        assert!(!pending(&pool, &guard.known).await.unwrap().is_empty());
        let peers = other_servers(&pool).await.unwrap();
        let names: Vec<&str> = peers.iter().map(|p| p.application_name.as_str()).collect();
        assert_eq!(names, ["", "cctui-server/0.0.1"]);
        assert!(!guard.clear(&pool).await.unwrap());

        let waiting = tokio::spawn({
            let pool = pool.clone();
            async move { guard.wait(&pool).await }
        });
        tokio::time::sleep(SETTLE).await;
        assert!(!waiting.is_finished(), "waits while older servers are connected");
        unlabelled.close().await.unwrap();
        tokio::time::sleep(SETTLE).await;
        assert!(!waiting.is_finished(), "waits for every older server");
        labelled_older.close().await.unwrap();
        tokio::time::timeout(PROMPT, waiting)
            .await
            .expect("proceeds once the older servers are gone")
            .unwrap()
            .unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn same_version_replica_does_not_wait() {
    with_isolated_database("guard_same_version", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        let replica = connect_as(&base, Some(&application_name())).await;
        let guard = guard();
        assert!(!pending(&pool, &guard.known).await.unwrap().is_empty());
        assert_eq!(other_servers(&pool).await.unwrap(), Vec::<Peer>::new());
        tokio::time::timeout(PROMPT, guard.wait(&pool))
            .await
            .expect("a replica of the same version never blocks")
            .unwrap();
        replica.close().await.unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn nothing_pending_starts_immediately_even_with_an_older_server() {
    with_isolated_database("guard_nothing_pending", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        crate::db::migrate(&pool, true).await.unwrap();
        let older = connect_as(&base, None).await;
        let guard = guard();
        assert_eq!(pending(&pool, &guard.known).await.unwrap(), Vec::<String>::new());
        assert_eq!(other_servers(&pool).await.unwrap().len(), 1);
        tokio::time::timeout(PROMPT, guard.wait(&pool))
            .await
            .expect("nothing to migrate, nothing to wait for")
            .unwrap();
        older.close().await.unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn unrelated_clients_do_not_count_as_servers() {
    with_isolated_database("guard_unrelated_clients", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        let psql = connect_as(&base, Some("psql")).await;
        let other_app = connect_as(&base, Some("grafana")).await;
        assert_eq!(other_servers(&pool).await.unwrap(), Vec::<Peer>::new());
        psql.close().await.unwrap();
        other_app.close().await.unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn the_override_migrates_with_an_older_server_connected() {
    with_isolated_database("guard_override", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        let older = connect_as(&base, None).await;
        let guard = Guard { proceed_anyway: true, ..guard() };
        tokio::time::timeout(PROMPT, guard.wait(&pool))
            .await
            .expect("the override does not wait")
            .unwrap();
        assert!(guard.clear(&pool).await.unwrap());
        older.close().await.unwrap();
        pool.close().await;
    })
    .await;
}

#[test]
fn the_wait_log_names_the_older_servers_and_the_way_out() {
    let peer = |pid| Peer {
        pid,
        application_name: String::new(),
        client: "10.0.0.7".to_owned(),
        since: "2026-12-11 01:02:03 UTC".to_owned(),
    };
    let blocked = Blocked {
        pending: vec!["workspace 30→31".to_owned()],
        peers: (1..=7).map(peer).collect(),
    };
    let message = blocked.message();
    for part in [
        "workspace 30→31",
        "7 connection(s)",
        "pid 1 unlabelled",
        "from 10.0.0.7",
        "and 2 more",
        "Recreate",
        "CCTUI_MIGRATE_WITH_OLD_SERVERS=1",
    ] {
        assert!(message.contains(part), "{part} missing from: {message}");
    }
    assert!(!message.contains("pid 6 "), "{message}");
}

#[tokio::test]
async fn probes_pass_liveness_fail_readiness_and_release_the_address() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let probes = Probes::on(listener);
    let get = |path: &str| reqwest::get(format!("http://{addr}{path}"));
    assert_eq!(get("/health").await.unwrap().status(), reqwest::StatusCode::OK);
    assert_eq!(get("/readyz").await.unwrap().status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    probes.stop().await;
    tokio::net::TcpListener::bind(addr).await.expect("the address is free for the server");
}
