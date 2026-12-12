use std::time::Duration;

use cctui_server_kernel::test_support::with_isolated_database;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};

use super::{
    Blocked, Guard, Known, Peer, Pending, Probes, Stream, application_name, other_servers, pending,
};

const SETTLE: Duration = Duration::from_millis(300);
const PROMPT: Duration = Duration::from_secs(5);

fn guard() -> Guard {
    Guard {
        known: crate::db::known_streams(true),
        proceed_anyway: false,
        unlabelled_grace: Duration::from_hours(1),
        poll: Duration::from_millis(50),
        started: std::time::Instant::now(),
    }
}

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
    let options = base.clone().application_name(name.unwrap_or_default());
    PgConnection::connect_with(&options).await.unwrap()
}

#[tokio::test]
async fn older_server_blocks_pending_migrations_until_it_leaves() {
    with_isolated_database("guard_older_server_blocks", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        let unlabelled = connect_as(&base, None).await;
        let labelled_older = connect_as(&base, Some("cctui-server/0.0.1")).await;
        let guard = Guard { unlabelled_grace: Duration::ZERO, ..guard() };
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
        assert!(!waiting.is_finished(), "a labelled older server holds past any grace");
        labelled_older.close().await.unwrap();
        tokio::time::timeout(PROMPT, waiting)
            .await
            .expect("proceeds once the labelled older server is gone")
            .unwrap()
            .unwrap();
        unlabelled.close().await.unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn an_unlabelled_connection_only_delays_migration_for_the_grace() {
    with_isolated_database("guard_unlabelled_grace", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        let unlabelled = connect_as(&base, None).await;
        let grace = Duration::from_secs(1);
        let held = Guard { unlabelled_grace: grace, ..guard() };
        assert!(!held.clear(&pool).await.unwrap(), "held during the grace");
        tokio::time::timeout(PROMPT, held.wait(&pool))
            .await
            .expect("an unlabelled connection never holds past the grace")
            .unwrap();
        assert!(held.started.elapsed() >= grace, "proceeded before the grace ended");
        assert!(held.clear(&pool).await.unwrap());
        assert_eq!(other_servers(&pool).await.unwrap().len(), 1, "still connected");

        let no_grace = Guard { unlabelled_grace: Duration::ZERO, ..guard() };
        assert!(no_grace.clear(&pool).await.unwrap(), "a zero grace never waits");
        unlabelled.close().await.unwrap();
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
        assert_eq!(pending(&pool, &guard.known).await.unwrap(), Vec::<Pending>::new());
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

/// A migrated database plus one fixture stream the database has not recorded.
fn with_fixture(breaking: Vec<i64>) -> Known {
    let mut known = crate::db::known_streams(true);
    known.packages.push(Stream { package: "fixture", latest: 2, breaking });
    known
}

#[tokio::test]
async fn additive_pending_migration_proceeds_with_an_older_server() {
    with_isolated_database("guard_additive_pending", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        crate::db::migrate(&pool, true).await.unwrap();
        let older = connect_as(&base, Some("cctui-server/0.0.1")).await;
        let unlabelled = connect_as(&base, None).await;
        let guard = Guard { known: with_fixture(Vec::new()), ..guard() };
        let pending = pending(&pool, &guard.known).await.unwrap();
        assert_eq!(pending, [Pending { stream: "fixture 0→2".to_owned(), breaking: false }]);
        assert_eq!(other_servers(&pool).await.unwrap().len(), 2);
        assert!(guard.clear(&pool).await.unwrap());
        tokio::time::timeout(PROMPT, guard.wait(&pool))
            .await
            .expect("additive migrations apply while an older server runs")
            .unwrap();
        older.close().await.unwrap();
        unlabelled.close().await.unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn breaking_pending_migration_waits_for_an_older_server() {
    with_isolated_database("guard_breaking_pending", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        crate::db::migrate(&pool, true).await.unwrap();
        let older = connect_as(&base, Some("cctui-server/0.0.1")).await;
        let guard = Guard { known: with_fixture(vec![2]), ..guard() };
        let pending = pending(&pool, &guard.known).await.unwrap();
        assert_eq!(
            pending,
            [Pending { stream: "fixture 0→2 (breaking: [2])".to_owned(), breaking: true }]
        );
        assert!(!guard.clear(&pool).await.unwrap());
        let waiting = tokio::spawn({
            let pool = pool.clone();
            async move { guard.wait(&pool).await }
        });
        tokio::time::sleep(SETTLE).await;
        assert!(!waiting.is_finished(), "a breaking migration waits for the older server");
        older.close().await.unwrap();
        tokio::time::timeout(PROMPT, waiting)
            .await
            .expect("proceeds once the older server is gone")
            .unwrap()
            .unwrap();
        pool.close().await;
    })
    .await;
}

#[tokio::test]
async fn a_breaking_version_already_applied_does_not_hold_later_additive_ones() {
    with_isolated_database("guard_breaking_applied", |isolated| async move {
        let (pool, base) = ours(isolated).await;
        crate::db::migrate(&pool, true).await.unwrap();
        sqlx::query(
            "INSERT INTO _cctui_schema_migrations (package,version,checksum,installation) \
             VALUES ('fixture', 1, '\\x00'::bytea, 'bootstrap')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let older = connect_as(&base, Some("cctui-server/0.0.1")).await;
        let guard = Guard { known: with_fixture(vec![1]), ..guard() };
        let pending = pending(&pool, &guard.known).await.unwrap();
        assert_eq!(pending, [Pending { stream: "fixture 1→2".to_owned(), breaking: false }]);
        assert!(guard.clear(&pool).await.unwrap());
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
    let mut blocked = Blocked {
        pending: vec!["workspace 30→31".to_owned()],
        peers: (1..=7).map(peer).collect(),
    };
    let grace = Duration::from_mins(3);
    let unlabelled = blocked.message(grace);
    for part in [
        "workspace 30→31",
        "7 unlabelled connection(s)",
        "pid 1 unlabelled",
        "from 10.0.0.7",
        "and 2 more",
        "up to 180s (CCTUI_MIGRATE_UNLABELLED_GRACE_SECS)",
        "Recreate",
        "CCTUI_MIGRATE_WITH_OLD_SERVERS=1",
    ] {
        assert!(unlabelled.contains(part), "{part} missing from: {unlabelled}");
    }
    assert!(!unlabelled.contains("pid 6 "), "{unlabelled}");
    let now = blocked.migrating_now(grace);
    assert!(now.starts_with("MIGRATING NOW with 7 unlabelled"), "{now}");
    assert!(now.contains("pid 1 unlabelled"), "{now}");

    blocked.peers[0].application_name = "cctui-server/0.34.0-beta.8".to_owned();
    let labelled = blocked.message(grace);
    assert!(labelled.contains("from another cctui-server version"), "{labelled}");
    assert!(labelled.contains("cctui-server/0.34.0-beta.8"), "{labelled}");
    assert!(!labelled.contains("180s"), "{labelled}");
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

#[tokio::test]
async fn a_rolled_back_server_refuses_a_newer_breaking_migration_and_boots_on_an_additive_one() {
    with_isolated_database("guard_newer_breaking", |pool| async move {
        crate::db::migrate(&pool, true).await.unwrap();
        let newer = cctui_server_kernel::schema::core::MIGRATIONS.len() + 1;
        let newer = i64::try_from(newer).unwrap();
        sqlx::query(
            "INSERT INTO _cctui_schema_migrations (package,version,checksum,installation) \
             VALUES ('core', $1, '\\x00'::bytea, 'bootstrap')",
        )
        .bind(newer)
        .execute(&pool)
        .await
        .unwrap();
        crate::db::migrate(&pool, true).await.expect("an unknown additive migration is tolerated");

        sqlx::query("UPDATE _cctui_schema_migrations SET breaking = true WHERE package='core' AND version=$1")
            .bind(newer)
            .execute(&pool)
            .await
            .unwrap();
        let refused = crate::db::migrate(&pool, true)
            .await
            .expect_err("the schema step fails, so the server never becomes ready");
        let reason = refused.to_string();
        assert!(reason.contains(&format!("breaking core migrations [{newer}]")), "{reason}");
        assert!(reason.contains("newer release"), "{reason}");
    })
    .await;
}
