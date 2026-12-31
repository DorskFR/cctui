use std::time::Duration as StdDuration;

use axum::http::{Method, StatusCode};
use cctui_server_kernel::auth::{
    AuthConfig, KeyKind, NewKey, Scope, mint_secret, register_key, sha256_hex,
};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::key_authority::Grant;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::enroll_authority::{
    Enrolled, USER, call, cleanup, enroll, enrolled_key, expiry_of, key, seed_user, state,
};
use crate::state::AppState;

async fn machine_key(state: &AppState, enroller: &str) -> (Uuid, String) {
    let (code, body) = enroll(state, enroller, Enrolled::Machine).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let id = body["machine_id"].as_str().unwrap().parse().unwrap();
    (id, Enrolled::Machine.secret(&body))
}

async fn enrolled(pool: &sqlx::PgPool, uid: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE user_id = $1 AND kind IN ('machine', 'dispatcher')",
    )
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_machine_key_enrolls_nothing() {
    let name = "a_machine_key_enrolls_nothing";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let person = key(&pool, me, &USER, None).await;
    let (_, machine) = machine_key(&state, &person.token).await;
    let (grant, _) = enrolled_key(&pool, &machine).await;
    assert!(!grant.iter().any(|s| s == "enroll"), "a machine key is granted no enroll: {grant:?}");
    let principal = AuthConfig::new(vec![], pool.clone()).validate(&machine).await.unwrap();
    assert!(!principal.scopes.contains(&Scope::Enroll), "nor holds it");
    assert!(principal.scopes.contains(&Scope::Dispatch), "it still dispatches workers");

    let before = enrolled(&pool, me).await;
    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &machine, what).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{what:?}: a machine key enrolled: {body}");
    }
    assert_eq!(enrolled(&pool, me).await, before, "nothing was enrolled");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_machine_or_dispatcher_key_granted_enroll_before_the_upgrade_enrolls_nothing() {
    let name = "a_machine_or_dispatcher_key_granted_enroll_before_the_upgrade_enrolls_nothing";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    for kind in ["machine", "dispatcher"] {
        let token = format!("cctui_m_{}", mint_secret());
        let hash = sha256_hex(&token);
        let (machine_id, dispatcher_id) = (Uuid::new_v4(), Uuid::new_v4());
        if kind == "machine" {
            sqlx::query(
                "INSERT INTO machines (id, user_id, name, key_hash, kind) \
                 VALUES ($1, $2, $3, $4, 'persistent')",
            )
            .bind(machine_id)
            .bind(me)
            .bind(format!("pre-upgrade-{machine_id}"))
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        } else {
            sqlx::query(
                "INSERT INTO dispatchers (id, user_id, name, kind, key_hash) \
                 VALUES ($1, $2, $3, 'http', $4)",
            )
            .bind(dispatcher_id)
            .bind(me)
            .bind(format!("pre-upgrade-{dispatcher_id}"))
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        }
        let new = NewKey {
            user_id: me,
            key_hash: &hash,
            key_preview: None,
            label: Some("pre-upgrade"),
            kind,
            machine_id: (kind == "machine").then_some(machine_id),
            dispatcher_id: (kind == "dispatcher").then_some(dispatcher_id),
            session_id: None,
            passkey_id: None,
        };
        register_key(&pool, new, Grant::fixture(USER, None)).await.unwrap();
        let before = enrolled(&pool, me).await;
        for what in Enrolled::BOTH {
            let (code, body) = enroll(&state, &token, what).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "a {kind} key enrolled a {what:?}: {body}");
        }
        assert_eq!(enrolled(&pool, me).await, before, "a {kind} key enrolled something");
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_plugin_labelled_user_key_is_a_read_only_plugin_key() {
    let name = "a_plugin_labelled_user_key_is_a_read_only_plugin_key";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let token = cctui_server_kernel::auth::user_token(&mint_secret());
    let hash = sha256_hex(&token);
    let new = NewKey {
        user_id: me,
        key_hash: &hash,
        key_preview: None,
        label: Some("plugin:tonbo"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    register_key(&pool, new, Grant::fixture(USER, None)).await.unwrap();
    let principal = AuthConfig::new(vec![], pool.clone()).validate_principal(&token).await.unwrap();
    assert_eq!(principal.kind, KeyKind::Plugin("tonbo".into()));
    assert_eq!(principal.ctx.scopes, [Scope::Read].into(), "a plugin key only reads");
    let before = enrolled(&pool, me).await;
    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &token, what).await;
        assert!(!code.is_success(), "a plugin key enrolled a {what:?}: {code} {body}");
    }
    assert_eq!(enrolled(&pool, me).await, before);
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn an_older_client_asking_for_a_permanent_key_gets_one_from_any_enroller() {
    let name = "an_older_client_asking_for_a_permanent_key_gets_one_from_any_enroller";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let narrow = key(&pool, me, &[Scope::Read, Scope::Enroll], None).await;
    for what in Enrolled::BOTH {
        let (uri, mut body) = what.request();
        body["permanent"] = json!(true);
        let (code, body) = call(&state, &narrow.token, Method::POST, uri, Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: the old field is ignored, not refused: {body}");
        let (grant, stored) = enrolled_key(&pool, &what.secret(&body)).await;
        assert!(grant.iter().all(|s| s == "read"), "{what:?}: within the enroller: {grant:?}");
        assert_eq!(stored, None, "{what:?}");
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn deenroll_with_a_cached_key_the_machine_no_longer_holds_retires_nothing() {
    let name = "deenroll_with_a_cached_key_the_machine_no_longer_holds_retires_nothing";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let person = key(&pool, me, &USER, None).await;
    let (machine_id, old) = machine_key(&state, &person.token).await;
    assert!(state.auth_config().validate(&old).await.is_some(), "the cache holds the old key");

    let successor = format!("cctui_m_{}", mint_secret());
    let hash = sha256_hex(&successor);
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE key_hash = $1")
        .bind(sha256_hex(&old))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE machines SET key_hash = $2 WHERE id = $1")
        .bind(machine_id)
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();
    let new = NewKey {
        user_id: me,
        key_hash: &hash,
        key_preview: None,
        label: Some("successor"),
        kind: "machine",
        machine_id: Some(machine_id),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    register_key(&pool, new, Grant::fixture([Scope::Read], None)).await.unwrap();

    let (code, body) = call(&state, &old, Method::POST, "/deenroll", None).await;
    assert!(!code.is_success(), "a stale machine key deenrolled the machine: {code} {body}");
    let deleted: bool =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM machines WHERE id = $1")
            .bind(machine_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!deleted, "the machine is still enrolled");
    let fresh = AuthConfig::new(vec![], pool.clone());
    assert!(fresh.validate(&successor).await.is_some(), "its current key still works");

    let (code, body) = call(&state, &successor, Method::POST, "/deenroll", None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "its own key deenrolls it: {body}");
    cleanup(&pool, &[me]).await;
}

async fn bound_worker(pool: &sqlx::PgPool, uid: Uuid, issuer: Uuid, dispatcher: Uuid) -> String {
    let token = format!("cctui_m_{}", mint_secret());
    let hash = sha256_hex(&token);
    let new = NewKey {
        user_id: uid,
        key_hash: &hash,
        key_preview: None,
        label: Some("bound-worker"),
        kind: "ephemeral",
        machine_id: None,
        dispatcher_id: None,
        session_id: Some("bound-worker-session"),
        passkey_id: None,
    };
    let id = register_key(
        pool,
        new,
        Grant::fixture([Scope::Read], Some(Utc::now() + Duration::hours(1))),
    )
    .await
    .unwrap();
    cctui_server_kernel::key_authority::bind_worker_key(pool, id, dispatcher).await.unwrap();
    cctui_server_kernel::key_authority::bind_worker_issuer(pool, id, issuer).await.unwrap();
    token
}

async fn dispatcher(
    pool: &sqlx::PgPool,
    uid: Uuid,
    expires_in: Option<Duration>,
) -> (Uuid, Uuid, String) {
    let id = Uuid::new_v4();
    let name = format!("np-dispatcher-{id}");
    let hash = sha256_hex(&mint_secret());
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind, key_hash) VALUES ($1, $2, $3, 'kubernetes', $4)",
    )
    .bind(id)
    .bind(uid)
    .bind(&name)
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    let new = NewKey {
        user_id: uid,
        key_hash: &hash,
        key_preview: None,
        label: Some("np-dispatcher"),
        kind: "dispatcher",
        machine_id: None,
        dispatcher_id: Some(id),
        session_id: None,
        passkey_id: None,
    };
    let grant = Grant::fixture([Scope::Read, Scope::Dispatch], expires_in.map(|d| Utc::now() + d));
    let key_id = register_key(pool, new, grant).await.unwrap();
    (id, key_id, name)
}

#[tokio::test]
async fn a_cached_worker_ends_when_its_dispatcher_or_issuer_key_expires() {
    let name = "a_cached_worker_ends_when_its_dispatcher_or_issuer_key_expires";
    let Some((pool, _)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    for ending in ["dispatcher", "issuer"] {
        let soon = Some(Duration::milliseconds(1500));
        let (dispatcher_id, _, _) =
            dispatcher(&pool, me, (ending == "dispatcher").then_some(soon).flatten()).await;
        let issuer = key(
            &pool,
            me,
            &USER,
            (ending == "issuer").then(|| Utc::now() + Duration::milliseconds(1500)),
        )
        .await;
        let worker = bound_worker(&pool, me, issuer.id, dispatcher_id).await;
        let cache = AuthConfig::new(vec![], pool.clone());
        assert!(cache.validate(&worker).await.is_some(), "{ending}: the worker authenticates");
        assert!(cache.is_cached(&sha256_hex(&worker)), "{ending}: and is cached");
        tokio::time::sleep(StdDuration::from_millis(1700)).await;
        assert!(
            cache.validate(&worker).await.is_none(),
            "{ending}: a cached worker outlived its {ending}'s key"
        );
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_worker_never_outlives_the_dispatcher_running_it() {
    let name = "a_worker_never_outlives_the_dispatcher_running_it";
    let Some((pool, mut state)) = state(name).await else { return };
    state.dispatchers = std::sync::Arc::new(
        cctui_server_dispatch::dispatchers::Registry::new()
            .with_hold(std::time::Duration::from_millis(200)),
    );
    let me = seed_user(&pool, &USER).await;
    let requester = key(&pool, me, &USER, None).await;
    let (dispatcher_id, dispatcher_key, dispatcher_name) =
        dispatcher(&pool, me, Some(Duration::minutes(5))).await;
    let body =
        json!({ "dispatcher": dispatcher_name, "timeout": 600, "payload": {"prompt": "go"} });
    let _ = call(&state, &requester.token, Method::POST, "/sessions/dispatch", Some(body)).await;
    let ends: Option<chrono::DateTime<Utc>> = sqlx::query_scalar(
        "SELECT expires_at FROM auth_keys WHERE kind = 'ephemeral' AND worker_dispatcher_id = $1",
    )
    .bind(dispatcher_id)
    .fetch_one(&pool)
    .await
    .expect("a worker key was minted for the dispatcher");
    let runner = expiry_of(&pool, dispatcher_key).await.unwrap();
    let ends = ends.expect("a worker key always expires");
    assert!(ends <= runner, "the worker ({ends}) outlives its dispatcher's key ({runner})");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_legacy_machine_credential_issues_no_worker() {
    let name = "a_legacy_machine_credential_issues_no_worker";
    let Some((pool, mut state)) = state(name).await else { return };
    let accept = std::sync::Arc::new(super::worker_key_caps::Accept::default());
    state.dispatchers = std::sync::Arc::new(
        cctui_server_dispatch::dispatchers::Registry::new().with(accept.clone()),
    );
    let me = seed_user(&pool, &USER).await;
    let legacy = format!("cctui_m_{}", mint_secret());
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind) \
         VALUES ($1, $2, 'legacy-host', $3, 'persistent')",
    )
    .bind(Uuid::new_v4())
    .bind(me)
    .bind(sha256_hex(&legacy))
    .execute(&pool)
    .await
    .unwrap();
    let principal = AuthConfig::new(vec![], pool.clone()).validate(&legacy).await.unwrap();
    assert!(principal.scopes.contains(&Scope::Dispatch), "the legacy machine holds dispatch");
    let body = json!({
        "dispatcher": "worker-key-caps",
        "timeout": 600,
        "payload": {"prompt": "go", "permission_mode": "ask"},
    });
    let (code, body) = call(&state, &legacy, Method::POST, "/sessions/dispatch", Some(body)).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{body}");
    let workers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE user_id = $1 AND kind = 'ephemeral'",
    )
    .bind(me)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(workers, 0, "no worker key was issued");
    assert!(accept.worker_keys.lock().unwrap().is_empty(), "nothing was dispatched");
    cleanup(&pool, &[me]).await;
}

async fn machine_dispatches(state: &AppState, machine: &str) {
    let body = json!({
        "dispatcher": "worker-key-caps",
        "timeout": 600,
        "payload": {"prompt": "go", "permission_mode": "ask"},
    });
    let (code, body): (StatusCode, Value) =
        call(state, machine, Method::POST, "/sessions/dispatch", Some(body)).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{body}");
}

#[tokio::test]
async fn a_warm_worker_ends_when_its_machine_is_rotated_or_revoked() {
    let name = "a_warm_worker_ends_when_its_machine_is_rotated_or_revoked";
    let Some((pool, mut state)) = state(name).await else { return };
    let accept = std::sync::Arc::new(super::worker_key_caps::Accept::default());
    state.dispatchers = std::sync::Arc::new(
        cctui_server_dispatch::dispatchers::Registry::new().with(accept.clone()),
    );
    let admin = seed_user(&pool, &Scope::all()).await;
    let person = key(&pool, admin, &Scope::all(), None).await;
    for (method, suffix) in [(Method::POST, "/rotate"), (Method::DELETE, "")] {
        let (machine_id, machine) = machine_key(&state, &person.token).await;
        machine_dispatches(&state, &machine).await;
        let worker = accept.worker_keys.lock().unwrap().last().cloned().unwrap();
        assert!(state.auth_config().validate(&worker).await.is_some(), "{suffix}: warm worker");
        let uri = format!("/admin/machines/{machine_id}{suffix}");
        let (code, body) = call(&state, &person.token, method.clone(), &uri, None).await;
        assert!(code.is_success(), "{method} {uri}: {code} {body}");
        assert!(
            state.auth_config().validate(&worker).await.is_none(),
            "{method} {uri}: a warm worker outlived the machine key that issued it"
        );
    }
    cleanup(&pool, &[admin]).await;
}
