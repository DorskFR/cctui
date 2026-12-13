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

#[derive(Default)]
struct Accept {
    worker_keys: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl cctui_server_dispatch::dispatchers::Dispatcher for Accept {
    fn id(&self) -> &'static str {
        "worker-key-caps"
    }

    async fn dispatch(
        &self,
        spec: &cctui_server_dispatch::dispatchers::DispatchSpec<'_>,
    ) -> Result<
        cctui_server_dispatch::dispatchers::DispatchHandle,
        cctui_server_dispatch::dispatchers::DispatchError,
    > {
        if let Some(key) = spec.payload["cctui_machine_key"].as_str() {
            self.worker_keys.lock().unwrap().push(key.to_owned());
        }
        Ok(cctui_server_dispatch::dispatchers::DispatchHandle {
            handle: format!("jobs/{}", spec.session_id),
            namespace: None,
            status: None,
            queue_position: None,
            exposure: None,
        })
    }
}

struct Dispatching {
    pool: sqlx::PgPool,
    state: crate::state::AppState,
    accept: std::sync::Arc<Accept>,
    token: String,
    key_id: Uuid,
}

impl Dispatching {
    async fn new(name: &str) -> Option<Self> {
        Self::with_key(name, &[Scope::Read, Scope::Dispatch]).await
    }

    async fn with_key(name: &str, scopes: &[Scope]) -> Option<Self> {
        let pool = pool(name).await?;
        let mut state = crate::state::AppState::for_test(pool.clone());
        let accept = std::sync::Arc::new(Accept::default());
        state.dispatchers = std::sync::Arc::new(
            cctui_server_dispatch::dispatchers::Registry::new().with(accept.clone()),
        );
        let uid = seed_user(&pool).await;
        let mut conn = pool.acquire().await.unwrap();
        cctui_server_kernel::store::acls::set_user_ceiling(
            &mut conn,
            uid,
            &[Scope::Read, Scope::Dispatch],
        )
        .await
        .unwrap();
        drop(conn);
        let token = cctui_server_kernel::auth::user_token(&mint_secret());
        let hash = sha256_hex(&token);
        let key_id =
            register_key(&pool, new_key(uid, &hash), Grant::fixture(scopes.iter().copied(), None))
                .await
                .unwrap();
        Some(Self { pool, state, accept, token, key_id })
    }

    async fn dispatch(&self) -> (axum::http::StatusCode, serde_json::Value) {
        use tower::ServiceExt;
        let (api, _, _) = crate::build_api_routes().into_parts();
        let app = api
            .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
            .layer(axum::Extension(self.state.auth_config.clone()))
            .with_state(self.state.clone());
        let body = serde_json::json!({
            "dispatcher": "worker-key-caps",
            "timeout": 600,
            "payload": {"prompt": "go"},
        });
        let request = axum::http::Request::builder()
            .method(axum::http::Method::POST)
            .uri("/sessions/dispatch")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    fn last_worker_key(&self) -> String {
        self.accept.worker_keys.lock().unwrap().last().cloned().expect("a worker key went out")
    }

    async fn worker_keys(&self) -> Vec<Option<chrono::DateTime<chrono::Utc>>> {
        sqlx::query_scalar(
            "SELECT k.expires_at FROM auth_keys k JOIN auth_keys c ON c.user_id = k.user_id \
             WHERE c.id = $1 AND k.kind = 'ephemeral' ORDER BY k.created_at",
        )
        .bind(self.key_id)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn a_worker_key_takes_the_callers_live_expiry_not_the_one_it_authenticated_with() {
    let Some(d) = Dispatching::new("worker_key_takes_the_callers_live_expiry").await else {
        return;
    };
    assert_eq!(d.dispatch().await.0, axum::http::StatusCode::ACCEPTED);
    let shortened = chrono::Utc::now() + chrono::Duration::minutes(10);
    sqlx::query("UPDATE auth_keys SET expires_at = $2 WHERE id = $1")
        .bind(d.key_id)
        .bind(shortened)
        .execute(&d.pool)
        .await
        .unwrap();
    assert_eq!(d.dispatch().await.0, axum::http::StatusCode::ACCEPTED);
    let keys = d.worker_keys().await;
    assert_eq!(keys.len(), 2);
    let second = keys[1].expect("a worker key always expires");
    assert!(
        second <= shortened + chrono::Duration::seconds(1),
        "the worker key ({second}) outlives the caller's current expiry ({shortened})"
    );
}

#[tokio::test]
async fn a_caller_revoked_after_it_authenticated_mints_no_worker_key() {
    let Some(d) = Dispatching::new("caller_revoked_after_it_authenticated").await else {
        return;
    };
    assert_eq!(d.dispatch().await.0, axum::http::StatusCode::ACCEPTED);
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(d.key_id)
        .execute(&d.pool)
        .await
        .unwrap();
    let (status, body) = d.dispatch().await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(d.worker_keys().await.len(), 1, "no second worker key");
}

#[tokio::test]
async fn a_caller_that_lost_dispatch_after_it_authenticated_mints_no_worker_key() {
    let Some(d) = Dispatching::new("caller_lost_dispatch_after_it_authenticated").await else {
        return;
    };
    assert_eq!(d.dispatch().await.0, axum::http::StatusCode::ACCEPTED);
    sqlx::query("DELETE FROM key_acls WHERE key_id = $1 AND scope = 'dispatch'")
        .bind(d.key_id)
        .execute(&d.pool)
        .await
        .unwrap();
    let (status, body) = d.dispatch().await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN, "{body}");
    assert_eq!(d.worker_keys().await.len(), 1, "no second worker key");
}

struct Worker {
    pool: sqlx::PgPool,
    owner: Uuid,
    dispatcher: Uuid,
    dispatcher_key: Uuid,
    bound: String,
    unbound: String,
}

impl Worker {
    async fn new(pool: sqlx::PgPool) -> Self {
        let (owner, user) = (seed_user(&pool).await, seed_user(&pool).await);
        let dispatcher = Uuid::new_v4();
        let dispatcher_hash = sha256_hex(&mint_secret());
        sqlx::query(
            "INSERT INTO dispatchers (id, user_id, name, kind, key_hash) \
             VALUES ($1, $2, $3, 'kubernetes', $4)",
        )
        .bind(dispatcher)
        .bind(owner)
        .bind(format!("worker-key-caps-{dispatcher}"))
        .bind(&dispatcher_hash)
        .execute(&pool)
        .await
        .unwrap();
        let mut key = new_key(owner, &dispatcher_hash);
        key.kind = "dispatcher";
        key.dispatcher_id = Some(dispatcher);
        let dispatcher_key =
            register_key(&pool, key, Grant::fixture([Scope::Dispatch], None)).await.unwrap();
        let worker = |session: &'static str| {
            let pool = pool.clone();
            async move {
                let token = format!("cctui_m_{}", mint_secret());
                let hash = sha256_hex(&token);
                let mut key = new_key(user, &hash);
                key.kind = "ephemeral";
                key.session_id = Some(session);
                let id =
                    register_key(&pool, key, Grant::fixture([Scope::Read], None)).await.unwrap();
                (token, id)
            }
        };
        let (bound, bound_id) = worker("worker-key-caps-bound").await;
        let (unbound, _) = worker("worker-key-caps-unbound").await;
        cctui_server_kernel::key_authority::bind_worker_key(&pool, bound_id, dispatcher)
            .await
            .unwrap();
        Self { pool, owner, dispatcher, dispatcher_key, bound, unbound }
    }

    async fn authenticates(&self, token: &str) -> bool {
        AuthConfig::new(vec![], self.pool.clone()).validate(token).await.is_some()
    }

    async fn set(&self, sql: &'static str, id: Uuid) {
        sqlx::query(sql).bind(id).execute(&self.pool).await.unwrap();
    }

    async fn check(&self, when: &str, bound_lives: bool) {
        assert_eq!(self.authenticates(&self.bound).await, bound_lives, "{when}: the bound worker");
        assert!(self.authenticates(&self.unbound).await, "{when}: an unbound worker is unaffected");
    }
}

#[tokio::test]
async fn a_worker_key_authenticates_only_while_its_dispatcher_does() {
    let name = "a_worker_key_authenticates_only_while_its_dispatcher_does";
    cctui_server_kernel::test_support::with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let w = Worker::new(pool).await;
        w.check("a live dispatcher", true).await;

        let key = "UPDATE auth_keys SET revoked_at = now() WHERE id = $1";
        w.set(key, w.dispatcher_key).await;
        w.check("its dispatcher key revoked", false).await;
        w.set("UPDATE auth_keys SET revoked_at = NULL WHERE id = $1", w.dispatcher_key).await;
        w.check("its dispatcher key restored", true).await;

        w.set("UPDATE auth_keys SET expires_at = now() WHERE id = $1", w.dispatcher_key).await;
        w.check("its dispatcher key expired", false).await;
        w.set("UPDATE auth_keys SET expires_at = NULL WHERE id = $1", w.dispatcher_key).await;

        w.set("UPDATE users SET disabled_at = now() WHERE id = $1", w.owner).await;
        w.check("the dispatcher's owner disabled", false).await;
        w.set("UPDATE users SET disabled_at = NULL WHERE id = $1", w.owner).await;
        w.check("the dispatcher's owner enabled again", true).await;

        let rotated = sha256_hex(&mint_secret());
        sqlx::query("UPDATE dispatchers SET key_hash = $2 WHERE id = $1")
            .bind(w.dispatcher)
            .bind(&rotated)
            .execute(&w.pool)
            .await
            .unwrap();
        w.check("its dispatcher rotated onto another key", true).await;

        let delete = "UPDATE dispatchers SET revoked_at = now(), deleted_at = now() WHERE id = $1";
        w.set(delete, w.dispatcher).await;
        w.check("its dispatcher deleted", false).await;
    })
    .await;
}

#[tokio::test]
async fn revoking_the_issuing_key_ends_the_worker_keys_it_minted() {
    let Some(d) = Dispatching::new("revoking_the_issuing_key_ends_its_worker_keys").await else {
        return;
    };
    assert_eq!(d.dispatch().await.0, axum::http::StatusCode::ACCEPTED);
    let worker = d.last_worker_key();
    let fresh = || AuthConfig::new(vec![], d.pool.clone());
    assert!(fresh().validate(&worker).await.is_some(), "the worker key works");
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(d.key_id)
        .execute(&d.pool)
        .await
        .unwrap();
    assert!(fresh().validate(&worker).await.is_none(), "it dies with the key that minted it");
}

#[tokio::test]
async fn a_worker_key_holds_no_scope_its_issuer_lacks() {
    let Some(d) =
        Dispatching::with_key("a_worker_key_holds_no_scope_its_issuer_lacks", &[Scope::Dispatch])
            .await
    else {
        return;
    };
    assert_eq!(d.dispatch().await.0, axum::http::StatusCode::ACCEPTED);
    let worker = sha256_hex(&d.last_worker_key());
    let scopes: Vec<String> = sqlx::query_scalar(
        "SELECT a.scope FROM key_acls a JOIN auth_keys k ON k.id = a.key_id WHERE k.key_hash = $1",
    )
    .bind(worker)
    .fetch_all(&d.pool)
    .await
    .unwrap();
    assert!(scopes.is_empty(), "an issuer without read mints no read: {scopes:?}");
}

async fn legacy_dispatch_machine(pool: &sqlx::PgPool) -> (Uuid, String) {
    let uid = seed_user(pool).await;
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, &[Scope::Read])
        .await
        .unwrap();
    drop(conn);
    let token = format!("cctui_m_{}", mint_secret());
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind) \
         VALUES (gen_random_uuid(), $1, 'dispatch', $2, 'dispatch')",
    )
    .bind(uid)
    .bind(sha256_hex(&token))
    .execute(pool)
    .await
    .unwrap();
    (uid, token)
}

#[tokio::test]
async fn a_dispatch_machine_hash_never_authenticates_as_a_legacy_machine() {
    let name = "a_dispatch_machine_hash_never_authenticates_as_a_legacy_machine";
    cctui_server_kernel::test_support::with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let (_, token) = legacy_dispatch_machine(&pool).await;
        let auth = AuthConfig::new(vec![], pool.clone());
        assert!(auth.validate(&token).await.is_none());
    })
    .await;
}

#[tokio::test]
async fn a_dispatch_machine_hash_has_no_standing_under_lock() {
    let name = "a_dispatch_machine_hash_has_no_standing_under_lock";
    cctui_server_kernel::test_support::with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let (uid, token) = legacy_dispatch_machine(&pool).await;
        let caller = cctui_server_kernel::auth::AuthContext {
            user_id: uid,
            key_id: Uuid::new_v4(),
            machine_id: None,
            scopes: [Scope::Read].into(),
            expires_at: None,
        };
        let mut tx = pool.begin().await.unwrap();
        let standing = cctui_server_kernel::key_authority::lock_caller(
            &mut tx,
            &caller,
            &sha256_hex(&token),
            uid,
        )
        .await
        .unwrap();
        assert!(standing.is_none());
    })
    .await;
}

#[tokio::test]
async fn migration_49_revokes_the_copied_keys_of_dispatch_machines_only() {
    let name = "migration_49_revokes_the_copied_keys_of_dispatch_machines";
    cctui_server_kernel::test_support::with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let migration = crate::schema::MIGRATIONS
            .iter()
            .find(|m| m.version == 49)
            .expect("migration 49 revokes the dispatch machines' copied keys");
        let uid = seed_user(&pool).await;
        let machine = |kind: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO machines (id, user_id, name, key_hash, kind) \
                     VALUES (gen_random_uuid(), $1, $2, $3, $2) RETURNING id",
                )
                .bind(uid)
                .bind(kind)
                .bind(sha256_hex(&mint_secret()))
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let (dispatch, persistent) = (machine("dispatch").await, machine("persistent").await);
        let key = |kind: &'static str, machine_id: Uuid| {
            let pool = pool.clone();
            async move {
                let hash = sha256_hex(&mint_secret());
                let mut new = new_key(uid, &hash);
                new.kind = kind;
                new.machine_id = Some(machine_id);
                if kind == "ephemeral" {
                    new.session_id = Some("migration-49");
                }
                register_key(&pool, new, Grant::fixture([Scope::Read], None)).await.unwrap()
            }
        };
        let copied = key("machine", dispatch).await;
        let worker = key("ephemeral", dispatch).await;
        let other = key("machine", persistent).await;

        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(migration.sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let revoked = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, bool>(
                    "SELECT revoked_at IS NOT NULL FROM auth_keys WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert!(revoked(copied).await, "the dispatch machine's copied key");
        assert!(!revoked(worker).await, "a worker key on the dispatch machine");
        assert!(!revoked(other).await, "another machine's key");
    })
    .await;
}

#[tokio::test]
async fn rearming_never_revives_an_expired_worker_key() {
    let name = "rearming_never_revives_an_expired_worker_key";
    cctui_server_kernel::test_support::with_isolated_database(name, |pool| async move {
        cctui_server_kernel::schema::core::bootstrap(&pool).await.unwrap();
        let uid = seed_user(&pool).await;
        let token = format!("cctui_m_{}", mint_secret());
        let hash = sha256_hex(&token);
        let mut new = new_key(uid, &hash);
        new.kind = "ephemeral";
        new.session_id = Some("rearm-expired");
        let expired = chrono::Utc::now() - chrono::Duration::minutes(1);
        register_key(&pool, new, Grant::fixture([Scope::Read], Some(expired))).await.unwrap();
        let rearmed = cctui_server_kernel::key_authority::rearm_ephemeral_key(&pool, &hash, 3600.0)
            .await
            .unwrap();
        assert_eq!(rearmed, 0);
        assert!(AuthConfig::new(vec![], pool.clone()).validate(&token).await.is_none());
    })
    .await;
}
