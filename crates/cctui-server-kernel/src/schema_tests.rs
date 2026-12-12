use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use super::core::{self, bootstrap};
use super::{
    LockWait, Migration, Superseded, hex, install_package, install_package_accepting,
    migration_connection, migration_connection_reporting,
};
use crate::test_support::with_isolated_database;

const FIRST: Migration =
    Migration { version: 1, name: "first", sql: "CREATE TABLE fixture_rollback (id bigint);" };
const SECOND: Migration = Migration {
    version: 2,
    name: "second",
    sql: "ALTER TABLE fixture_rollback ADD COLUMN later text;",
};
const THIRD: Migration =
    Migration { version: 3, name: "third", sql: "CREATE TABLE fixture_newer (id bigint);" };

async fn versions(pool: &PgPool, package: &str) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT version FROM _cctui_schema_migrations WHERE package=$1 ORDER BY version",
    )
    .bind(package)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn older_binary_boots_on_a_db_with_newer_migrations() {
    with_isolated_database("schema_newer_history", |pool| async move {
        bootstrap(&pool).await.unwrap();
        let mut conn = migration_connection(&pool).await.unwrap();
        install_package(&mut conn, "fixture", &[FIRST, SECOND, THIRD], false).await.unwrap();
        install_package(&mut conn, "fixture", &[FIRST], false)
            .await
            .expect("a binary knowing a prefix of the history boots");
        install_package(&mut conn, "fixture", &[FIRST, SECOND], false).await.unwrap();
        assert_eq!(versions(&pool, "fixture").await, [1, 2, 3], "the newer history is kept");
        drop(conn);

        let newer = i64::try_from(core::MIGRATIONS.len()).unwrap() + 1;
        sqlx::query(
            "INSERT INTO _cctui_schema_migrations (package,version,checksum,installation) \
             VALUES ('core', $1, '\\x00'::bytea, 'bootstrap')",
        )
        .bind(newer)
        .execute(&pool)
        .await
        .unwrap();
        bootstrap(&pool).await.expect("core boots after a newer release migrated it");
        assert_eq!(versions(&pool, "core").await.last(), Some(&newer));
    })
    .await;
}

#[tokio::test]
async fn altered_checksum_is_still_refused() {
    with_isolated_database("schema_altered_checksum", |pool| async move {
        bootstrap(&pool).await.unwrap();
        let mut conn = migration_connection(&pool).await.unwrap();
        install_package(&mut conn, "fixture", &[FIRST, SECOND, THIRD], false).await.unwrap();
        sqlx::query(
            "UPDATE _cctui_schema_migrations SET checksum='\\x00'::bytea \
             WHERE package='fixture' AND version=2",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        let altered = install_package(&mut conn, "fixture", &[FIRST, SECOND], false).await;
        assert!(altered.is_err(), "a known version recorded with other text: {altered:?}");
        let renumbered = Migration { version: 2, ..THIRD };
        assert!(
            install_package(&mut conn, "fixture", &[FIRST, renumbered], false).await.is_err(),
            "a newer history does not excuse a mismatched known prefix"
        );
        drop(conn);
        sqlx::query("UPDATE _cctui_schema_migrations SET checksum='\\x00'::bytea WHERE package='core' AND version=1")
            .execute(&pool)
            .await
            .unwrap();
        assert!(bootstrap(&pool).await.is_err(), "an altered core baseline is refused");
    })
    .await;
}

#[tokio::test]
async fn superseded_checksum_is_accepted_with_a_newer_history() {
    with_isolated_database("schema_superseded_newer", |pool| async move {
        bootstrap(&pool).await.unwrap();
        let mut conn = migration_connection(&pool).await.unwrap();
        install_package(&mut conn, "fixture", &[FIRST, SECOND, THIRD], false).await.unwrap();
        let earlier = Sha256::digest(b"ALTER TABLE fixture_rollback ADD COLUMN earlier text;");
        sqlx::query(
            "UPDATE _cctui_schema_migrations SET checksum=$1 WHERE package='fixture' AND version=2",
        )
        .bind(earlier.to_vec())
        .execute(&mut *conn)
        .await
        .unwrap();
        assert!(install_package(&mut conn, "fixture", &[FIRST, SECOND], false).await.is_err());
        let checksum: &'static str = Box::leak(hex(&earlier).into_boxed_str());
        let superseded = [Superseded { version: 2, checksum }];
        install_package_accepting(&mut conn, "fixture", &[FIRST, SECOND], false, &superseded)
            .await
            .expect("the earlier text of an amended migration still counts");
    })
    .await;
}

#[tokio::test]
async fn lock_wait_logs_while_another_holds_the_lock() {
    with_isolated_database("schema_lock_wait", |pool| async move {
        let holder_app = "cctui-server/9.9.9-holder";
        let options = (*pool.connect_options()).clone().application_name(holder_app);
        let holder_pool =
            PgPoolOptions::new().max_connections(1).connect_with(options).await.unwrap();
        let holder = migration_connection(&holder_pool).await.unwrap();
        let waits = Arc::new(Mutex::new(Vec::<LockWait>::new()));
        let waiter = tokio::spawn({
            let (pool, waits) = (pool.clone(), Arc::clone(&waits));
            async move {
                migration_connection_reporting(&pool, Duration::from_millis(300), move |wait| {
                    waits.lock().unwrap().push(wait.clone());
                })
                .await
                .map(drop)
            }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!waiter.is_finished(), "keeps waiting while the lock is held");
        let seen = waits.lock().unwrap().clone();
        assert!(seen.len() >= 2, "reported on the first miss and again later: {seen:?}");
        assert!(seen[0].waited < Duration::from_millis(300), "{seen:?}");
        assert!(seen[1].waited >= Duration::from_millis(300), "{seen:?}");
        let holder_seen = seen[0].holder.as_deref().expect("the holder is visible");
        assert!(holder_seen.contains(holder_app), "{holder_seen}");
        assert!(seen[0].message().contains(holder_app), "{}", seen[0].message());

        drop(holder);
        tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("acquires once the holder is gone")
            .unwrap()
            .unwrap();
        holder_pool.close().await;
    })
    .await;
}

#[test]
fn a_lock_wait_without_a_visible_holder_still_says_why_it_waits() {
    let wait = LockWait { waited: Duration::from_secs(90), holder: None };
    let message = wait.message();
    assert!(message.contains("90s"), "{message}");
    assert!(message.contains("a session this role cannot see"), "{message}");
    assert!(message.contains("schema migration lock"), "{message}");
}
