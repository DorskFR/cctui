use cctui_server_kernel::schema::{
    Migration, MigrationConnection, adopt, install_package, migration_connection,
};
use cctui_server_kernel::test_support::with_isolated_database;
use cctui_server_sessions::routes::context::{
    DispatchCoords, SpawnScope, list_for_user, matching_memories, resolve_rules,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const SHIPPED_0016: &str = include_str!("superseded/0016_drop_outboxes.sql");
const SHIPPED_0032: &str = include_str!("superseded/0032_context_reach_foreign_machines.sql");

fn as_shipped(upto: usize, shipped: &[(i64, &'static str)]) -> Vec<Migration> {
    super::MIGRATIONS[..upto]
        .iter()
        .map(|m| {
            shipped
                .iter()
                .find(|(v, _)| *v == m.version)
                .map_or(*m, |(_, sql)| Migration { sql, ..*m })
        })
        .collect()
}

async fn installed_until(pool: &sqlx::PgPool, stream: &[Migration]) -> MigrationConnection {
    cctui_server_kernel::schema::core::bootstrap(pool).await.unwrap();
    let mut conn = migration_connection(pool).await.unwrap();
    install_package(&mut conn, "workspace", &stream[..1], false).await.unwrap();
    adopt(&mut conn, "workspace", stream[1]).await.unwrap();
    install_package(&mut conn, "workspace", stream, false).await.unwrap();
    conn
}

async fn recorded_checksum(pool: &sqlx::PgPool, version: i64) -> String {
    let sum: Vec<u8> = sqlx::query_scalar(
        "SELECT checksum FROM _cctui_schema_migrations WHERE package = 'workspace' AND version = $1",
    )
    .bind(version)
    .fetch_one(pool)
    .await
    .unwrap();
    hex::encode(sum)
}

async fn seed_user(pool: &sqlx::PgPool) -> (Uuid, Uuid) {
    let (user, machine) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $1::text, $1::text)")
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, 'm', $1::text)",
    )
    .bind(machine)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    (user, machine)
}

async fn seed_item(
    pool: &sqlx::PgPool,
    user: Uuid,
    kind: &str,
    name: &str,
    filters: serde_json::Value,
    enabled: bool,
) {
    sqlx::query(
        "INSERT INTO context_items (user_id, kind, name, title, body, filters, enabled) \
         VALUES ($1, $2, $3, $3, $3, $4, $5)",
    )
    .bind(user)
    .bind(kind)
    .bind(name)
    .bind(filters)
    .bind(enabled)
    .execute(pool)
    .await
    .unwrap();
}

fn dispatched(owner: Uuid, dir: &str) -> SpawnScope {
    SpawnScope {
        working_dir: Some(dir.to_owned()),
        adapter: Some("claude-code".to_owned()),
        dispatch: Some(DispatchCoords {
            owner,
            dispatcher: Some("d1".into()),
            profile: Some("p".into()),
        }),
        ..SpawnScope::default()
    }
}

#[test]
fn superseded_checksums_are_the_shipped_texts_and_differ_from_the_current_ones() {
    for (version, shipped) in [(16, SHIPPED_0016), (32, SHIPPED_0032)] {
        let s = super::SUPERSEDED.iter().find(|s| s.version == version).unwrap();
        assert_eq!(hex::encode(Sha256::digest(shipped.as_bytes())), s.checksum, "{version}");
        let current = super::MIGRATIONS.iter().find(|m| m.version == version).unwrap();
        assert_ne!(hex::encode(Sha256::digest(current.sql.as_bytes())), s.checksum, "{version}");
    }
}

#[tokio::test]
async fn drop_outboxes_folds_leftover_rows_instead_of_refusing() {
    with_isolated_database("drop_outboxes_folds_leftovers", |pool| async move {
        let mut conn = installed_until(&pool, &super::MIGRATIONS[..15]).await;
        let (user, machine) = seed_user(&pool).await;
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, machine_uuid, user_id, working_dir) VALUES \
               ('live', 'm', $1, $2, '/w'), ('draft-1', 'm', $1, $2, '/w')",
        )
        .bind(machine)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, machine_id, working_dir) VALUES ('ownerless', 'gone', '/w')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (pending, dead, sending, ownerless, sent) =
            (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for (id, session, state) in [
            (pending, "live", "scheduled"),
            (dead, "live", "dead"),
            (sending, "live", "sending"),
            (ownerless, "ownerless", "scheduled"),
            (sent, "live", "sent"),
        ] {
            sqlx::query(
                "INSERT INTO session_message_queue \
                   (id, session_id, body, state, deliver_at, next_attempt_at, sent_at) \
                 VALUES ($1, $2, 'hello', $3, now() + interval '1 hour', now(), \
                         CASE WHEN $3 = 'sent' THEN now() - interval '3 days' END)",
            )
            .bind(id)
            .bind(session)
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO draft_launch_queue (draft_id, user_id, launch_at, next_attempt_at) \
             VALUES ('draft-1', $1, now() + interval '1 hour', now())",
        )
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();

        super::provision(&mut conn, true).await.expect("0.31 leftovers do not block the upgrade");
        drop(conn);

        let status = async |id: Uuid| {
            sqlx::query_scalar::<_, String>("SELECT status FROM inbox_events WHERE id = $1")
                .bind(id)
                .fetch_optional(&pool)
                .await
                .unwrap()
        };
        assert_eq!(status(pending).await.as_deref(), Some("pending"));
        assert_eq!(status(dead).await.as_deref(), Some("dead"));
        assert_eq!(status(sending).await.as_deref(), Some("claimed"));
        assert_eq!(status(ownerless).await, None, "no owner, no lane");
        assert_eq!(status(sent).await, None, "a terminal row is dropped");
        let draft: (String, String, String) = sqlx::query_as(
            "SELECT e.status, e.user_id::text, e.payload->>'kind' FROM inbox_events e \
             JOIN inbox_lanes l ON l.id = e.lane_id \
             WHERE e.source = 'timer' AND e.source_id = 'draft-1' AND l.key = 'draft:draft-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(draft, ("pending".to_owned(), user.to_string(), "draft_launch".to_owned()));
        let left: (bool, bool) = sqlx::query_as(
            "SELECT to_regclass('session_message_queue') IS NULL, \
                    to_regclass('draft_launch_queue') IS NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(left, (true, true));
    })
    .await;
}

#[tokio::test]
async fn upgrade_from_031_keeps_context_reaching_dispatched_workers() {
    with_isolated_database("upgrade_031_context_dispatch", |pool| async move {
        let mut conn = installed_until(&pool, &super::MIGRATIONS[..15]).await;
        let (user, machine) = seed_user(&pool).await;
        let m = machine.to_string();
        for (kind, name, filters, enabled) in [
            ("rule", "open", serde_json::json!({}), true),
            (
                "rule",
                "under-w",
                serde_json::json!({"paths": ["/w"], "adapters": ["claude-code"]}),
                true,
            ),
            ("rule", "no-machines", serde_json::json!({"machines": []}), true),
            ("rule", "elsewhere", serde_json::json!({"paths": ["/elsewhere"]}), true),
            ("rule", "on-a-machine", serde_json::json!({"machines": [m]}), true),
            ("rule", "disabled", serde_json::json!({}), false),
            ("memory", "note", serde_json::json!({}), true),
            ("memory", "machine-note", serde_json::json!({"machines": [m]}), true),
        ] {
            seed_item(&pool, user, kind, name, filters, enabled).await;
        }

        super::provision(&mut conn, true).await.unwrap();
        drop(conn);

        let items = list_for_user(&pool, user).await.unwrap();
        let names = |items: Vec<cctui_proto::api::context::ContextItem>| {
            items.into_iter().map(|i| i.name).collect::<Vec<_>>()
        };
        let scope = dispatched(user, "/w/repo");
        assert_eq!(names(resolve_rules(&items, &scope)), ["no-machines", "open", "under-w"]);
        assert_eq!(names(matching_memories(&items, &scope)), ["note"]);
        let other = dispatched(Uuid::new_v4(), "/w/repo");
        assert!(resolve_rules(&items, &other).is_empty(), "another user's dispatch");
        let by = |n: &str| items.iter().find(|i| i.name == n).unwrap().match_.clone();
        assert!(by("elsewhere").dispatch, "its path filter still decides");
        assert!(!by("on-a-machine").dispatch);
        assert!(!by("disabled").dispatch);
        assert!(by("open").dispatchers.is_empty() && by("open").profiles.is_empty());
    })
    .await;
}

#[tokio::test]
async fn context_items_on_an_upgraded_instance_keep_their_dispatch_choice() {
    with_isolated_database("upgraded_context_dispatch_choice", |pool| async move {
        let stream = as_shipped(32, &[(16, SHIPPED_0016), (32, SHIPPED_0032)]);
        let mut conn = installed_until(&pool, &stream).await;
        let (user, _) = seed_user(&pool).await;
        seed_item(&pool, user, "rule", "kept-off", serde_json::json!({}), true).await;
        seed_item(
            &pool,
            user,
            "rule",
            "kept-narrow",
            serde_json::json!({"dispatch": true, "dispatchers": ["d2"]}),
            true,
        )
        .await;

        super::provision(&mut conn, true).await.unwrap();
        drop(conn);

        let filters: Vec<(String, serde_json::Value)> =
            sqlx::query_as("SELECT name, filters FROM context_items ORDER BY name")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            filters,
            [
                (
                    "kept-narrow".to_owned(),
                    serde_json::json!({"dispatch": true, "dispatchers": ["d2"]})
                ),
                ("kept-off".to_owned(), serde_json::json!({})),
            ]
        );
        let items = list_for_user(&pool, user).await.unwrap();
        assert!(resolve_rules(&items, &dispatched(user, "/w")).is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_previously_shipped_checksum_is_still_accepted() {
    with_isolated_database("superseded_checksum_accepted", |pool| async move {
        let stream = as_shipped(super::MIGRATIONS.len(), &[(16, SHIPPED_0016), (32, SHIPPED_0032)]);
        let mut conn = installed_until(&pool, &stream).await;
        let shipped = |sql: &str| hex::encode(Sha256::digest(sql.as_bytes()));

        super::provision(&mut conn, true).await.expect("the shipped texts are accepted");
        assert_eq!(recorded_checksum(&pool, 16).await, shipped(SHIPPED_0016), "not rewritten");
        assert_eq!(recorded_checksum(&pool, 32).await, shipped(SHIPPED_0032), "not re-run");
        install_package(&mut conn, "workspace", &stream, false)
            .await
            .expect("a binary from before the amendment still boots");

        sqlx::query(
            "UPDATE _cctui_schema_migrations SET checksum = sha256('altered') \
             WHERE package = 'workspace' AND version = 32",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(super::provision(&mut conn, true).await.is_err(), "any other text is refused");
    })
    .await;
}

type Ledger = Vec<(i64, String, String, bool)>;

async fn ledger(pool: &sqlx::PgPool) -> Ledger {
    sqlx::query_as(
        "SELECT version, encode(checksum, 'hex'), installation, breaking \
         FROM _cctui_schema_migrations WHERE package = 'workspace' ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn installed_on(pool: &sqlx::PgPool) -> Vec<(i64, String)> {
    sqlx::query_as(
        "SELECT version, installed_on::text FROM _cctui_schema_migrations \
         WHERE package = 'workspace' ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn shape(pool: &sqlx::PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT format('column %s.%s %s %s', table_name, column_name, data_type, is_nullable) \
           FROM information_schema.columns WHERE table_schema = 'public' \
         UNION ALL SELECT 'index ' || indexdef FROM pg_indexes WHERE schemaname = 'public' \
         UNION ALL SELECT format('trigger %s.%s', tgrelid::regclass, tgname) \
           FROM pg_trigger WHERE NOT tgisinternal \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

fn other_line(sql_53: &'static str) -> Vec<Migration> {
    let mut stream = super::MIGRATIONS[..52].to_vec();
    stream.push(Migration { version: 53, name: "drop_redteam_runs", sql: sql_53 });
    stream
}

async fn installed_as_other_line(pool: &sqlx::PgPool, sql_53: &'static str) -> MigrationConnection {
    let conn = installed_until(pool, &other_line(sql_53)).await;
    let breaking: Vec<i64> = cctui_server_kernel::schema::breaking(super::COMPAT)
        .filter(|v| *v < 53)
        .chain([53])
        .collect();
    sqlx::query(
        "UPDATE _cctui_schema_migrations SET breaking = true \
         WHERE package = 'workspace' AND version = ANY($1)",
    )
    .bind(breaking)
    .execute(pool)
    .await
    .unwrap();
    conn
}

fn drop_redteam_runs() -> &'static str {
    super::MIGRATIONS.iter().find(|m| m.name == "drop_redteam_runs").unwrap().sql
}

#[test]
fn the_renumbered_checksum_is_this_lines_drop_redteam_runs() {
    let [entry] = super::RENUMBERED else { panic!("one renumbered migration") };
    let moved = super::MIGRATIONS.iter().find(|m| m.version == entry.moved_to).unwrap();
    assert_eq!(moved.name, "drop_redteam_runs");
    assert_eq!(hex::encode(Sha256::digest(moved.sql.as_bytes())), entry.checksum);
}

#[tokio::test]
async fn a_database_from_the_other_numbering_ends_in_this_lines_state() {
    with_isolated_database("renumbered_reference", |fresh| async move {
        cctui_server_kernel::schema::core::bootstrap(&fresh).await.unwrap();
        let mut conn = migration_connection(&fresh).await.unwrap();
        super::provision(&mut conn, true).await.unwrap();
        drop(conn);
        let (want_ledger, want_shape) = (ledger(&fresh).await, shape(&fresh).await);

        with_isolated_database("renumbered_other_line", |pool| async move {
            let mut conn = installed_as_other_line(&pool, drop_redteam_runs()).await;
            let before = installed_on(&pool).await;
            sqlx::query(
                "INSERT INTO _cctui_schema_migrations (package, version, checksum, installation) \
                 VALUES ('fixture', 1, '\\x00', 'bootstrap')",
            )
            .execute(&pool)
            .await
            .unwrap();

            super::provision(&mut conn, true).await.expect("the other numbering upgrades");
            assert_eq!(ledger(&pool).await, want_ledger, "recorded as this line records it");
            assert_eq!(shape(&pool).await, want_shape, "the same schema as a fresh install");
            let after = installed_on(&pool).await;
            assert_eq!(after[..52], before[..52], "the shared prefix is untouched");
            assert_eq!(after[53], (54, before[52].1.clone()), "the drop keeps when it ran");

            super::provision(&mut conn, true).await.expect("a second start is a no-op");
            assert_eq!(installed_on(&pool).await, after, "realigned once");
            let fixture: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM _cctui_schema_migrations WHERE package = 'fixture'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(fixture, 1, "other packages are not touched");
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn a_database_on_this_numbering_is_not_realigned() {
    with_isolated_database("renumbered_this_line", |pool| async move {
        let mut conn = installed_until(&pool, &super::MIGRATIONS[..53]).await;
        let before = installed_on(&pool).await;
        let claim_token = recorded_checksum(&pool, 53).await;

        super::provision(&mut conn, true).await.unwrap();
        assert_eq!(installed_on(&pool).await[..53], before[..], "53 stays where it ran");
        assert_eq!(recorded_checksum(&pool, 53).await, claim_token);
        assert_eq!(recorded_checksum(&pool, 54).await, super::RENUMBERED[0].checksum);
        let versions: Vec<i64> = ledger(&pool).await.iter().map(|r| r.0).collect();
        assert_eq!(versions, (1..=55).collect::<Vec<_>>());
    })
    .await;
}

#[tokio::test]
async fn an_unknown_migration_53_is_still_refused() {
    with_isolated_database("renumbered_unknown", |pool| async move {
        let mut conn = installed_as_other_line(&pool, "SELECT 53;").await;
        let before = (ledger(&pool).await, installed_on(&pool).await, shape(&pool).await);

        let refused = super::provision(&mut conn, true).await;
        assert!(
            refused.as_ref().is_err_and(|e| e.to_string().contains("unsupported or altered")),
            "{refused:?}"
        );
        let after = (ledger(&pool).await, installed_on(&pool).await, shape(&pool).await);
        assert_eq!(after, before, "a refused history is left as it was");
    })
    .await;
}
