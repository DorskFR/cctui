use cctui_server_kernel::auth::{AuthConfig, NewKey, Scope, mint_secret, register_key, sha256_hex};
use cctui_server_kernel::key_authority::Grant;
use uuid::Uuid;

async fn pool(name: &str) -> Option<sqlx::PgPool> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    Some(sqlx::PgPool::connect(&url).await.expect("connect test db"))
}

async fn seed_user(pool: &sqlx::PgPool) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("worker-key-caps-{uid}"))
        .bind(format!("not-a-sha-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    uid
}

fn new_key(user_id: Uuid, key_hash: &str) -> NewKey<'_> {
    NewKey {
        user_id,
        key_hash,
        key_preview: None,
        label: Some("worker-key-caps"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    }
}

#[tokio::test]
async fn a_reregistered_key_hash_is_refused_and_the_first_grant_is_untouched() {
    let Some(pool) = pool("a_reregistered_key_hash_is_refused").await else { return };
    let (owner, intruder) = (seed_user(&pool).await, seed_user(&pool).await);
    let hash = sha256_hex(&mint_secret());
    let id = register_key(&pool, new_key(owner, &hash), Grant::fixture([Scope::Read], None))
        .await
        .unwrap();

    let expiry = chrono::Utc::now() + chrono::Duration::hours(1);
    let again = register_key(
        &pool,
        new_key(intruder, &hash),
        Grant::fixture([Scope::Read, Scope::Spawn, Scope::Admin], Some(expiry)),
    )
    .await;
    assert!(again.is_err(), "a second registration of one hash is an error: {again:?}");

    let (user_id, expires_at): (Uuid, Option<chrono::DateTime<chrono::Utc>>) =
        sqlx::query_as("SELECT user_id, expires_at FROM auth_keys WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((user_id, expires_at), (owner, None));
    let scopes: Vec<String> =
        sqlx::query_scalar("SELECT scope FROM key_acls WHERE key_id = $1 ORDER BY scope")
            .bind(id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(scopes, ["read"]);
}

#[tokio::test]
async fn seeding_the_env_admin_on_every_boot_keeps_one_working_admin_key() {
    let Some(pool) = pool("seeding_the_env_admin_on_every_boot").await else { return };
    let token = format!("cctui_admin_{}", mint_secret());
    let auth = AuthConfig::new(vec![token.clone()], pool.clone());
    auth.seed_admin().await;
    auth.seed_admin().await;
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(&token))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    let fresh = AuthConfig::new(vec![], pool.clone());
    let ctx = fresh.validate(&token).await.expect("the seeded admin key authenticates");
    assert!(ctx.has(Scope::Admin));
}

#[tokio::test]
async fn migration_48_retires_every_plaintext_dispatch_machine_key() {
    let name = "migration_48_retires_dispatch_machine_keys";
    cctui_server_kernel::test_support::with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let migration = crate::schema::MIGRATIONS
            .iter()
            .find(|m| m.version == 48)
            .expect("migration 48 retires the legacy dispatch machine keys");
        let uid = seed_user(&pool).await;
        let legacy = format!("cctui_m_{}", mint_secret());
        let machine: Uuid = sqlx::query_scalar(
            "INSERT INTO machines (id, user_id, name, key_hash, kind, dispatch_key) \
             VALUES (gen_random_uuid(), $1, 'dispatch', $2, 'dispatch', $3) RETURNING id",
        )
        .bind(uid)
        .bind(sha256_hex(&legacy))
        .bind(&legacy)
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(migration.sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let (dispatch_key, key_hash): (Option<String>, String) =
            sqlx::query_as("SELECT dispatch_key, key_hash FROM machines WHERE id = $1")
                .bind(machine)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(dispatch_key, None);
        assert_ne!(key_hash, sha256_hex(&legacy), "the legacy key no longer resolves");
    })
    .await;
}
