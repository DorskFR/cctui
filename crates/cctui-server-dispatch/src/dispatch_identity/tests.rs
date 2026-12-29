use cctui_server_kernel::test_support::with_isolated_database;

use super::*;

async fn provisioned(pool: &PgPool) {
    cctui_server_kernel::schema::core::bootstrap(pool).await.unwrap();
}

fn request(dispatch_id: Uuid) -> RegisterRequest {
    RegisterRequest {
        dispatch_id,
        session_id: "sess-1".to_owned(),
        namespace: "cctui".to_owned(),
        job_name: "cctui-worker-0123456789ab".to_owned(),
        machine_key: "cctui_m_real".to_owned(),
        env: BTreeMap::from([("FEATURE_FLAG".to_owned(), "on".to_owned())]),
    }
}

async fn register_row(pool: &PgPool, req: &RegisterRequest) -> bool {
    let r = Registration {
        req,
        dispatcher_id: Uuid::new_v4(),
        user_id: Uuid::new_v4(),
        encrypted_machine_key: "sealed-key".to_owned(),
        encrypted_env: "sealed-env".to_owned(),
    };
    insert(pool, &r).await.unwrap()
}

fn pod(name: &str) -> jwt::PodIdentity {
    jwt::PodIdentity {
        issuer: "https://oidc.example.test".to_owned(),
        namespace: "cctui".to_owned(),
        pod_name: name.to_owned(),
        pod_uid: "pod-uid".to_owned(),
        service_account: Some("worker".to_owned()),
    }
}

#[tokio::test]
async fn a_dispatch_id_registers_once() {
    with_isolated_database("dispatch_identity_register_once", |pool| async move {
        provisioned(&pool).await;
        let req = request(Uuid::new_v4());
        assert!(register_row(&pool, &req).await);
        assert!(!register_row(&pool, &req).await, "a second registration is refused");
    })
    .await;
}

#[tokio::test]
async fn only_the_pod_that_redeemed_may_ask_again_and_not_for_long() {
    with_isolated_database("dispatch_identity_ask_again", |pool| async move {
        provisioned(&pool).await;
        let req = request(Uuid::new_v4());
        register_row(&pool, &req).await;
        let first = pod("cctui-worker-0123456789ab-x7k2p");
        let other = jwt::PodIdentity {
            pod_uid: "other-uid".to_owned(),
            ..pod("cctui-worker-0123456789ab-q9z4m")
        };
        let ask = |pod| claim(&pool, req.dispatch_id, pod);
        assert_eq!(ask(&first).await.unwrap().as_deref(), Some("sealed-key"));
        assert_eq!(ask(&first).await.unwrap().as_deref(), Some("sealed-key"), "a lost answer");
        assert_eq!(ask(&other).await.unwrap(), None, "another pod of the Job");

        let run = async |sql: &'static str| {
            sqlx::query(sql).bind(req.dispatch_id).execute(&pool).await.unwrap();
        };
        run("UPDATE dispatch_identities SET env_read_at = now() WHERE dispatch_id = $1").await;
        assert_eq!(ask(&first).await.unwrap(), None, "the worker has started");
        let kept = async || {
            forget_spent_keys(&pool).await.unwrap();
            sqlx::query_scalar::<_, bool>(
                "SELECT encrypted_machine_key IS NOT NULL FROM dispatch_identities \
                 WHERE dispatch_id = $1",
            )
            .bind(req.dispatch_id)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert!(kept().await, "within the two minutes");
        run("UPDATE dispatch_identities SET env_read_at = NULL, \
             redeemed_at = now() - interval '3 minutes' WHERE dispatch_id = $1")
        .await;
        assert_eq!(ask(&first).await.unwrap(), None, "too late");
        assert!(!kept().await, "a worker that never read its env leaves no key");
        let pod_name: Option<String> =
            sqlx::query_scalar("SELECT pod_name FROM dispatch_identities WHERE dispatch_id = $1")
                .bind(req.dispatch_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(pod_name.as_deref(), Some("cctui-worker-0123456789ab-x7k2p"));
    })
    .await;
}

#[tokio::test]
async fn concurrent_redeems_of_two_pods_hand_out_the_key_once() {
    with_isolated_database("dispatch_identity_concurrent", |pool| async move {
        provisioned(&pool).await;
        let req = request(Uuid::new_v4());
        register_row(&pool, &req).await;
        let one = pod("cctui-worker-0123456789ab-x7k2p");
        let two = jwt::PodIdentity { pod_uid: "other-uid".to_owned(), ..one.clone() };
        let (a, b) =
            tokio::join!(claim(&pool, req.dispatch_id, &one), claim(&pool, req.dispatch_id, &two));
        let won = [a.unwrap(), b.unwrap()].into_iter().flatten().count();
        assert_eq!(won, 1);
    })
    .await;
}

#[tokio::test]
async fn an_expired_registration_cannot_be_redeemed() {
    with_isolated_database("dispatch_identity_expired", |pool| async move {
        provisioned(&pool).await;
        let req = request(Uuid::new_v4());
        register_row(&pool, &req).await;
        sqlx::query(
            "UPDATE dispatch_identities SET expires_at = now() - interval '1 minute' \
             WHERE dispatch_id = $1",
        )
        .bind(req.dispatch_id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(binding(&pool, req.dispatch_id).await.unwrap().unwrap().expired);
        let pod = pod("cctui-worker-0123456789ab-x7k2p");
        assert_eq!(claim(&pool, req.dispatch_id, &pod).await.unwrap(), None);

        assert!(register_row(&pool, &request(Uuid::new_v4())).await);
        assert!(binding(&pool, req.dispatch_id).await.unwrap().is_none(), "pruned on register");
    })
    .await;
}

#[tokio::test]
async fn the_env_is_read_once_by_the_redeemed_key_only() {
    with_isolated_database("dispatch_identity_env", |pool| async move {
        provisioned(&pool).await;
        let req = request(Uuid::new_v4());
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'env-reader', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        register_by(&pool, &req, Uuid::new_v4(), user).await;
        worker_key(&pool, user, &req.machine_key).await;
        assert_eq!(
            take_env(&pool, req.dispatch_id, &req.machine_key).await.unwrap(),
            None,
            "nothing before redeem"
        );
        claim(&pool, req.dispatch_id, &pod("cctui-worker-0123456789ab-x7k2p")).await.unwrap();
        assert_eq!(take_env(&pool, req.dispatch_id, "another-key").await.unwrap(), None);
        assert_eq!(
            take_env(&pool, req.dispatch_id, &req.machine_key).await.unwrap().as_deref(),
            Some("sealed-env")
        );
        assert_eq!(take_env(&pool, req.dispatch_id, &req.machine_key).await.unwrap(), None);
        let sealed: Option<String> = sqlx::query_scalar(
            "SELECT encrypted_machine_key FROM dispatch_identities WHERE dispatch_id = $1",
        )
        .bind(req.dispatch_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(sealed, None, "the key is not kept once the worker has its env");
    })
    .await;
}

#[test]
fn registrations_name_real_kubernetes_objects_and_env_vars() {
    assert!(check_register(&request(Uuid::nil())).is_ok());
    let mut bad = request(Uuid::nil());
    bad.namespace = "Not_A_Namespace".to_owned();
    assert!(check_register(&bad).unwrap_err().contains("namespace"));
    let mut bad = request(Uuid::nil());
    bad.job_name = "-x".to_owned();
    assert!(check_register(&bad).unwrap_err().contains("job_name"));
    let mut bad = request(Uuid::nil());
    bad.machine_key = String::new();
    assert!(check_register(&bad).is_err());
    let mut bad = request(Uuid::nil());
    bad.env.insert("BAD-NAME".to_owned(), "x".to_owned());
    assert!(check_register(&bad).unwrap_err().contains("BAD-NAME"));
}

#[test]
fn a_rejection_names_its_reason_and_status() {
    let id = Uuid::nil();
    let (status, body) = rejected(id, &jwt::Rejection::UntrustedIssuer("https://x".into()));
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.error.contains("CCTUI_DISPATCH_TRUSTED_ISSUERS"), "{}", body.error);
    let (status, _) = rejected(id, &jwt::Rejection::WrongPod { job: "j".into(), pod: "p".into() });
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) =
        rejected(id, &jwt::Rejection::Keys { issuer: "i".into(), error: "down".into() });
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

async fn register_by(pool: &PgPool, req: &RegisterRequest, dispatcher_id: Uuid, user_id: Uuid) {
    let r = Registration {
        req,
        dispatcher_id,
        user_id,
        encrypted_machine_key: "sealed-key".to_owned(),
        encrypted_env: "sealed-env".to_owned(),
    };
    assert!(insert(pool, &r).await.unwrap());
}

async fn age_by_days(pool: &PgPool, days: i32) {
    for sql in [
        "UPDATE dispatch_identities SET created_at = created_at - make_interval(days => $1), \
         expires_at = expires_at - make_interval(days => $1)",
        "UPDATE auth_keys SET created_at = created_at - make_interval(days => $1), \
         expires_at = expires_at - make_interval(days => $1)",
    ] {
        sqlx::query(sql).bind(days).execute(pool).await.unwrap();
    }
}

#[tokio::test]
async fn a_held_queued_registration_outlives_the_ttl_while_an_unheld_one_still_expires() {
    with_isolated_database("dispatch_identity_hold", |pool| async move {
        provisioned(&pool).await;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'dispatch-owner', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let dispatcher = seed_expiring_dispatcher(&pool, user, "100 years").await;
        let mut queued = request(Uuid::new_v4());
        queued.machine_key = "cctui_m_queued".to_owned();
        let idle = request(Uuid::new_v4());
        register_by(&pool, &queued, dispatcher, user).await;
        register_by(&pool, &idle, dispatcher, user).await;
        bound_worker_key(&pool, user, &queued.machine_key, dispatcher).await;

        assert!(hold_queued(&pool, queued.dispatch_id, dispatcher).await.unwrap());
        assert!(
            !hold_queued(&pool, queued.dispatch_id, Uuid::new_v4()).await.unwrap(),
            "only the registering dispatcher can hold it"
        );
        age_by_days(&pool, 6).await;
        assert!(hold_queued(&pool, queued.dispatch_id, dispatcher).await.unwrap());
        age_by_days(&pool, 2).await;

        let pod = pod("cctui-worker-0123456789ab-x7k2p");
        assert!(binding(&pool, idle.dispatch_id).await.unwrap().unwrap().expired);
        assert_eq!(claim(&pool, idle.dispatch_id, &pod).await.unwrap(), None);
        assert!(
            !hold_queued(&pool, idle.dispatch_id, dispatcher).await.unwrap(),
            "an expired registration cannot be revived"
        );

        assert!(!binding(&pool, queued.dispatch_id).await.unwrap().unwrap().expired);
        let key_live: bool = sqlx::query_scalar(
            "SELECT expires_at > now() + interval '4 days' FROM auth_keys WHERE key_hash = $1",
        )
        .bind(cctui_server_kernel::auth::sha256_hex(&queued.machine_key))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(key_live, "the sealed worker key is kept alive with its registration");
        let sealed = claim(&pool, queued.dispatch_id, &pod).await.unwrap();
        assert_eq!(sealed.as_deref(), Some("sealed-key"));
        rearm_held_key(&pool, queued.dispatch_id).await.unwrap();
        let ttl: f64 = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM (expires_at - now()))::float8 FROM auth_keys \
             WHERE key_hash = $1",
        )
        .bind(cctui_server_kernel::auth::sha256_hex(&queued.machine_key))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!((1800.0..=1870.0).contains(&ttl), "the key gets its own lifetime back: {ttl}");
        assert!(
            !hold_queued(&pool, queued.dispatch_id, dispatcher).await.unwrap(),
            "a redeemed registration is no longer held"
        );
    })
    .await;
}

async fn seed_dispatcher(pool: &PgPool) -> (Uuid, String) {
    use cctui_server_kernel::auth::{NewKey, Scope, machine_token, mint_secret, register_key};
    let user_id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(format!("dispatcher-key-test-{user_id}"))
        .bind(format!("not-a-sha-{user_id}"))
        .execute(pool)
        .await
        .unwrap();
    let dispatcher_id = Uuid::new_v4();
    let token = machine_token(&mint_secret());
    let hash = cctui_server_kernel::auth::sha256_hex(&token);
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind, key_hash, key_preview) \
         VALUES ($1, $2, $3, 'http', $4, 'prev')",
    )
    .bind(dispatcher_id)
    .bind(user_id)
    .bind(format!("d-{dispatcher_id}"))
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    let key = NewKey {
        user_id,
        key_hash: &hash,
        key_preview: Some("prev"),
        label: Some("d"),
        kind: "dispatcher",
        machine_id: None,
        dispatcher_id: Some(dispatcher_id),
        session_id: None,
        passkey_id: None,
    };
    register_key(
        pool,
        key,
        cctui_server_kernel::key_authority::Grant::fixture(std::iter::once(Scope::Dispatch), None),
    )
    .await
    .unwrap();
    (dispatcher_id, token)
}

/// `/dispatch/register|hold` resolve through `dispatcher_of`, the dispatcher
/// auth and socket through `live_dispatcher`. A key revoked in `auth_keys` is
/// refused by both, even while its `dispatchers` row is still live.
#[tokio::test]
async fn revoked_dispatcher_key_is_refused_on_register_and_socket() {
    let name = "revoked_dispatcher_key_is_refused_on_register_and_socket";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let (dispatcher_id, token) = seed_dispatcher(&pool).await;
    let socket = || crate::targets::dispatcher::live_dispatcher(&pool, &token);

    assert_eq!(dispatcher_of(&pool, &token).await.unwrap().map(|d| d.0), Some(dispatcher_id));
    assert_eq!(socket().await.unwrap().map(|d| d.0), Some(dispatcher_id));

    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE dispatcher_id = $1")
        .bind(dispatcher_id)
        .execute(&pool)
        .await
        .unwrap();
    let live: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NULL AND deleted_at IS NULL FROM dispatchers WHERE id = $1",
    )
    .bind(dispatcher_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(live, "the dispatchers row alone still looks live");

    assert!(dispatcher_of(&pool, &token).await.unwrap().is_none(), "register/hold refuse it");
    assert!(socket().await.unwrap().is_none(), "the dispatcher socket refuses it");
}

#[tokio::test]
async fn a_dispatcher_sockets_key_stops_holding_once_revoked() {
    use cctui_server_kernel::auth::{CredentialCheck, Standing};
    let name = "a_dispatcher_sockets_key_stops_holding_once_revoked";
    let Some(url) = cctui_server_kernel::test_support::db_url(name) else { return };
    let pool = PgPool::connect(&url).await.expect("connect test db");
    let (dispatcher_id, token) = seed_dispatcher(&pool).await;
    let (_, user_id) = crate::targets::dispatcher::live_dispatcher(&pool, &token)
        .await
        .unwrap()
        .expect("the key resolves");
    let key = crate::targets::dispatcher::DispatcherKey {
        pool: pool.clone(),
        key: token,
        dispatcher_id,
        user_id,
    };
    assert_eq!(key.standing().await, Standing::Holds, "a live key holds");

    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE dispatcher_id = $1")
        .bind(dispatcher_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(key.standing().await, Standing::Lapsed, "a revoked key closes its socket");
}

async fn seed_expiring_dispatcher(pool: &PgPool, user: Uuid, lifetime: &str) -> Uuid {
    let dispatcher_id = Uuid::new_v4();
    let hash = cctui_server_kernel::auth::sha256_hex(&format!("dispatcher-{dispatcher_id}"));
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind, key_hash) \
         VALUES ($1, $2, $3, 'http', $4)",
    )
    .bind(dispatcher_id)
    .bind(user)
    .bind(format!("d-{dispatcher_id}"))
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auth_keys (user_id, key_hash, kind, dispatcher_id, expires_at) \
         VALUES ($1, $2, 'dispatcher', $3, now() + $4::interval)",
    )
    .bind(user)
    .bind(&hash)
    .bind(dispatcher_id)
    .bind(lifetime)
    .execute(pool)
    .await
    .unwrap();
    dispatcher_id
}

async fn worker_key_outlives_dispatcher(pool: &PgPool, worker: &str, dispatcher: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT w.expires_at > d.expires_at FROM auth_keys w, auth_keys d \
         WHERE w.key_hash = $1 AND d.dispatcher_id = $2",
    )
    .bind(cctui_server_kernel::auth::sha256_hex(worker))
    .bind(dispatcher)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn holding_and_rearming_never_extend_a_worker_key_past_its_dispatchers_key() {
    with_isolated_database("dispatch_identity_hold_capped", |pool| async move {
        provisioned(&pool).await;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'dispatch-owner', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let dispatcher = seed_expiring_dispatcher(&pool, user, "2 days").await;
        let mut queued = request(Uuid::new_v4());
        queued.machine_key = "cctui_m_capped".to_owned();
        register_by(&pool, &queued, dispatcher, user).await;
        bound_worker_key(&pool, user, &queued.machine_key, dispatcher).await;

        assert!(hold_queued(&pool, queued.dispatch_id, dispatcher).await.unwrap());
        assert!(
            !worker_key_outlives_dispatcher(&pool, &queued.machine_key, dispatcher).await,
            "a hold stops at the dispatcher key's expiry"
        );

        sqlx::query(
            "UPDATE auth_keys SET expires_at = now() + interval '10 minutes' \
             WHERE dispatcher_id = $1",
        )
        .bind(dispatcher)
        .execute(&pool)
        .await
        .unwrap();
        let pod = pod("cctui-worker-0123456789ab-x7k2p");
        assert!(claim(&pool, queued.dispatch_id, &pod).await.unwrap().is_some());
        rearm_held_key(&pool, queued.dispatch_id).await.unwrap();
        assert!(
            !worker_key_outlives_dispatcher(&pool, &queued.machine_key, dispatcher).await,
            "a re-armed key stops at the dispatcher key's expiry"
        );
    })
    .await;
}

async fn worker_key(pool: &PgPool, user: Uuid, machine_key: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO auth_keys (user_id, key_hash, kind, session_id, expires_at) \
         VALUES ($1, $2, 'ephemeral', 'sess-1', now() + interval '1 hour') RETURNING id",
    )
    .bind(user)
    .bind(cctui_server_kernel::auth::sha256_hex(machine_key))
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_env_is_served_only_to_a_worker_key_that_still_authenticates() {
    with_isolated_database("dispatch_identity_env_live_key", |pool| async move {
        provisioned(&pool).await;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'env-owner', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let dispatcher = seed_expiring_dispatcher(&pool, user, "1 day").await;
        let pod = pod("cctui-worker-0123456789ab-x7k2p");
        let registered = |machine_key: &'static str| {
            let pool = pool.clone();
            let pod = pod.clone();
            async move {
                let mut req = request(Uuid::new_v4());
                req.machine_key = machine_key.to_owned();
                register_by(&pool, &req, dispatcher, user).await;
                let key = worker_key(&pool, user, &req.machine_key).await;
                cctui_server_kernel::key_authority::bind_worker_key(&pool, key, dispatcher)
                    .await
                    .unwrap();
                claim(&pool, req.dispatch_id, &pod).await.unwrap();
                (req, key)
            }
        };
        let set = |sql: &'static str, id: Uuid| {
            let pool = pool.clone();
            async move { sqlx::query(sql).bind(id).execute(&pool).await.unwrap() }
        };
        let take = |req: &RegisterRequest| {
            let (pool, id, key) = (pool.clone(), req.dispatch_id, req.machine_key.clone());
            async move { take_env(&pool, id, &key).await.unwrap() }
        };

        let (req, key) = registered("cctui_m_reversible").await;
        set("UPDATE auth_keys SET revoked_at = now() WHERE id = $1", key).await;
        assert_eq!(take(&req).await, None, "a revoked worker key");
        set("UPDATE auth_keys SET revoked_at = NULL, expires_at = now() WHERE id = $1", key).await;
        assert_eq!(take(&req).await, None, "an expired worker key");
        set("UPDATE auth_keys SET expires_at = now() + interval '1 hour' WHERE id = $1", key).await;
        set("UPDATE users SET disabled_at = now() WHERE id = $1", user).await;
        assert_eq!(take(&req).await, None, "a worker key whose owner is disabled");
        set("UPDATE users SET disabled_at = NULL WHERE id = $1", user).await;
        assert_eq!(take(&req).await.as_deref(), Some("sealed-env"), "kept until then");

        let (req, _) = registered("cctui_m_dispatcher_revoked").await;
        set("UPDATE auth_keys SET revoked_at = now() WHERE dispatcher_id = $1", dispatcher).await;
        assert_eq!(take(&req).await, None, "a worker key whose dispatcher is revoked");
        set("UPDATE auth_keys SET revoked_at = NULL WHERE dispatcher_id = $1", dispatcher).await;
        assert_eq!(take(&req).await, None, "and it stays revoked when the dispatcher returns");
    })
    .await;
}

#[tokio::test]
async fn holding_and_rearming_never_extend_a_worker_key_past_its_issuer() {
    with_isolated_database("dispatch_identity_hold_capped_by_issuer", |pool| async move {
        provisioned(&pool).await;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'issuer-owner', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let issuer: Uuid = sqlx::query_scalar(
            "INSERT INTO auth_keys (user_id, key_hash, kind, expires_at) \
             VALUES ($1, 'issuer-hash', 'user', now() + interval '2 days') RETURNING id",
        )
        .bind(user)
        .fetch_one(&pool)
        .await
        .unwrap();
        let dispatcher = seed_expiring_dispatcher(&pool, user, "30 days").await;
        let mut queued = request(Uuid::new_v4());
        queued.machine_key = "cctui_m_issued".to_owned();
        register_by(&pool, &queued, dispatcher, user).await;
        let worker = bound_worker_key(&pool, user, &queued.machine_key, dispatcher).await;
        cctui_server_kernel::key_authority::bind_worker_issuer(&pool, worker, issuer)
            .await
            .unwrap();
        let outlives = || async {
            sqlx::query_scalar::<_, bool>(
                "SELECT w.expires_at > i.expires_at FROM auth_keys w, auth_keys i \
                 WHERE w.id = $1 AND i.id = $2",
            )
            .bind(worker)
            .bind(issuer)
            .fetch_one(&pool)
            .await
            .unwrap()
        };

        assert!(hold_queued(&pool, queued.dispatch_id, dispatcher).await.unwrap());
        assert!(!outlives().await, "a hold stops at the issuer's expiry");

        sqlx::query(
            "UPDATE auth_keys SET expires_at = now() + interval '10 minutes' WHERE id = $1",
        )
        .bind(issuer)
        .execute(&pool)
        .await
        .unwrap();
        let pod = pod("cctui-worker-0123456789ab-x7k2p");
        assert!(claim(&pool, queued.dispatch_id, &pod).await.unwrap().is_some());
        rearm_held_key(&pool, queued.dispatch_id).await.unwrap();
        assert!(!outlives().await, "a re-armed key stops at the issuer's expiry");
    })
    .await;
}

async fn bound_worker_key(pool: &PgPool, user: Uuid, machine_key: &str, dispatcher: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO auth_keys (user_id, key_hash, kind, session_id, expires_at, \
         worker_dispatcher_id) \
         VALUES ($1, $2, 'ephemeral', 'sess-1', now() + interval '31 minutes', $3) RETURNING id",
    )
    .bind(user)
    .bind(cctui_server_kernel::auth::sha256_hex(machine_key))
    .bind(dispatcher)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn expiry(pool: &PgPool, machine_key: &str) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE key_hash = $1")
        .bind(cctui_server_kernel::auth::sha256_hex(machine_key))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_hold_extends_only_a_worker_key_bound_to_the_holding_dispatcher() {
    with_isolated_database("dispatch_identity_hold_bound_only", |pool| async move {
        provisioned(&pool).await;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'hold-owner', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let (holder, other) = (
            seed_expiring_dispatcher(&pool, user, "30 days").await,
            seed_expiring_dispatcher(&pool, user, "30 days").await,
        );
        let mut unbound = request(Uuid::new_v4());
        unbound.machine_key = "cctui_m_unbound".to_owned();
        register_by(&pool, &unbound, holder, user).await;
        worker_key(&pool, user, &unbound.machine_key).await;
        let before = expiry(&pool, &unbound.machine_key).await;
        assert!(!hold_queued(&pool, unbound.dispatch_id, holder).await.unwrap());
        assert_eq!(expiry(&pool, &unbound.machine_key).await, before, "an unbound key is kept");

        let mut elsewhere = request(Uuid::new_v4());
        elsewhere.machine_key = "cctui_m_elsewhere".to_owned();
        register_by(&pool, &elsewhere, holder, user).await;
        bound_worker_key(&pool, user, &elsewhere.machine_key, other).await;
        assert!(!hold_queued(&pool, elsewhere.dispatch_id, holder).await.unwrap());

        let mut own = request(Uuid::new_v4());
        own.machine_key = "cctui_m_own".to_owned();
        register_by(&pool, &own, holder, user).await;
        bound_worker_key(&pool, user, &own.machine_key, holder).await;
        assert!(hold_queued(&pool, own.dispatch_id, holder).await.unwrap());
    })
    .await;
}

#[tokio::test]
async fn the_env_is_never_served_to_a_non_worker_key() {
    with_isolated_database("dispatch_identity_env_non_worker", |pool| async move {
        provisioned(&pool).await;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, 'env-user', 'h')")
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
        let req = request(Uuid::new_v4());
        register_by(&pool, &req, Uuid::new_v4(), user).await;
        sqlx::query(
            "INSERT INTO auth_keys (user_id, key_hash, kind, expires_at) \
             VALUES ($1, $2, 'user', now() + interval '1 hour')",
        )
        .bind(user)
        .bind(cctui_server_kernel::auth::sha256_hex(&req.machine_key))
        .execute(&pool)
        .await
        .unwrap();
        claim(&pool, req.dispatch_id, &pod("cctui-worker-0123456789ab-x7k2p")).await.unwrap();
        assert_eq!(take_env(&pool, req.dispatch_id, &req.machine_key).await.unwrap(), None);
    })
    .await;
}
