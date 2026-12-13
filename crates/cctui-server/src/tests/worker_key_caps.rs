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

struct Accept;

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
    token: String,
    key_id: Uuid,
}

impl Dispatching {
    async fn new(name: &str) -> Option<Self> {
        let pool = pool(name).await?;
        let mut state = crate::state::AppState::for_test(pool.clone());
        state.dispatchers = std::sync::Arc::new(
            cctui_server_dispatch::dispatchers::Registry::new().with(std::sync::Arc::new(Accept)),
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
        let key_id = register_key(
            &pool,
            new_key(uid, &hash),
            Grant::fixture([Scope::Read, Scope::Dispatch], None),
        )
        .await
        .unwrap();
        Some(Self { pool, state, token, key_id })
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
