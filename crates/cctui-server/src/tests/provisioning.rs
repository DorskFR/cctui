use std::time::Instant;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use cctui_proto::api::DaemonAuthRequest;
use cctui_server_kernel::auth::{
    AUTH_COOKIE, NewKey, Scope, mint_secret, register_key, sha256_hex, user_token,
};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::key_authority::{Grant, replace_key_scopes};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;
use uuid::Uuid;

use cctui_server_accounts::routes::auth::{LoginRequest, login};

use super::enroll_authority::{
    Enrolled, Key, USER, approve, call, cleanup, device_grant, enroll, enrolled_key, expiry_of,
    grant_of, key, names, pending_device_login, poll_once, returned_expiry, seed_user,
};
use crate::state::AppState;

struct Db {
    url: String,
    pool: sqlx::PgPool,
    state: AppState,
}

async fn db(name: &str) -> Option<Db> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool =
        PgPoolOptions::new().max_connections(8).connect(&url).await.expect("connect test db");
    let state = AppState::for_test(pool.clone());
    Some(Db { url, pool, state })
}

async fn passkey_session(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> Key {
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("passkey: provisioning"),
        kind: "passkey",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: Some(Uuid::new_v4()),
    };
    let expires_at = Some(Utc::now() + Duration::days(30));
    let id =
        register_key(pool, new, Grant::fixture(scopes.iter().copied(), expires_at)).await.unwrap();
    Key { token, id }
}

async fn enroll_permanent(state: &AppState, enroller: &str, what: Enrolled) -> (StatusCode, Value) {
    let (uri, mut body) = what.request();
    body["permanent"] = json!(true);
    call(state, enroller, Method::POST, uri, Some(body)).await
}

async fn primary_key(pool: &sqlx::PgPool, uid: Uuid) -> Key {
    let primary = key(pool, uid, &USER, None).await;
    sqlx::query("UPDATE users SET key_hash = $2 WHERE id = $1")
        .bind(uid)
        .bind(sha256_hex(&primary.token))
        .execute(pool)
        .await
        .unwrap();
    primary
}

async fn mint(db: &Db, uid: Uuid, by: &Key, expires_at: Option<DateTime<Utc>>) -> Key {
    let uri = format!("/users/{uid}/tokens");
    let body = json!({ "label": "minted", "expires_at": expires_at });
    let (code, minted) = call(&db.state, &by.token, Method::POST, &uri, Some(body)).await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    let token = minted["token"].as_str().expect("a minted token").to_owned();
    let id = key_id(&db.pool, &token).await;
    Key { token, id }
}

async fn key_id(pool: &sqlx::PgPool, token: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .expect("the key is registered")
}

async fn kind_of(pool: &sqlx::PgPool, token: &str) -> String {
    sqlx::query_scalar("SELECT kind FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .expect("the key is registered")
}

async fn device_login(state: &AppState, pool: &sqlx::PgPool, approver: &Key) -> String {
    let (device_code, user_code) = pending_device_login(pool).await;
    approve(state, approver, &user_code).await;
    poll_once(state, device_code).await.token.expect("the device key")
}

async fn enrolled_count(pool: &sqlx::PgPool, uid: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE user_id = $1 AND kind IN ('machine', 'dispatcher')",
    )
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn spawn_enroll(
    state: &AppState,
    token: &str,
    what: Enrolled,
) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    let (state, token) = (state.clone(), token.to_owned());
    let (uri, body) = what.request();
    tokio::spawn(async move { call(&state, &token, Method::POST, uri, Some(body)).await })
}

async fn hold_user(
    pool: &sqlx::PgPool,
    uid: Uuid,
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(uid)
        .execute(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

async fn wait_behind(url: &str, holder: i32) {
    let probe = sqlx::PgPool::connect(url).await.expect("connect test db");
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(holder)
        .fetch_one(&probe)
        .await
        .unwrap();
        if queued > 0 {
            return;
        }
        assert!(Instant::now() < deadline, "the enroll never queued on the held owner row");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_passkey_session_enrolls_a_permanent_key_whether_or_not_it_asks() {
    let name = "a_passkey_session_enrolls_a_permanent_key_whether_or_not_it_asks";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &USER).await;

    for what in Enrolled::BOTH {
        for (code, body) in [
            enroll_permanent(&db.state, &session.token, what).await,
            enroll(&db.state, &session.token, what).await,
        ] {
            assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
            let (grant, stored) = enrolled_key(&db.pool, &what.secret(&body)).await;
            assert_eq!(grant, what.kind_set(), "{what:?}");
            assert_eq!(stored, None, "{what:?}: the session's expiry reached the key");
            assert_eq!(returned_expiry(&body), None, "{what:?}");
        }
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_approved_by_a_sign_in_enrolls_a_permanent_key() {
    let name = "a_device_login_approved_by_a_sign_in_enrolls_a_permanent_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let primary = primary_key(&db.pool, me).await;
    let session = passkey_session(&db.pool, me, &USER).await;

    for (approver, label) in [(&primary, "primary key"), (&session, "passkey session")] {
        let device = device_login(&db.state, &db.pool, approver).await;
        let (code, body) = enroll(&db.state, &device, Enrolled::Machine).await;
        assert_eq!(code, StatusCode::OK, "approved by the {label}: {body}");
        let (_, stored) = enrolled_key(&db.pool, &Enrolled::Machine.secret(&body)).await;
        assert_eq!(stored, None, "approved by the {label}: got {stored:?}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_approved_by_a_minted_key_enrolls_a_permanent_key() {
    let name = "a_device_login_approved_by_a_minted_key_enrolls_a_permanent_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &USER).await;
    let minted = mint(&db, me, &session, Some(Utc::now() + Duration::days(1))).await;
    let lasting = key(&db.pool, me, &USER, None).await;

    for (approver, label) in [(&minted, "minted 1-day key"), (&lasting, "permanent minted key")] {
        let device = device_login(&db.state, &db.pool, approver).await;
        for what in Enrolled::BOTH {
            let (code, body) = enroll_permanent(&db.state, &device, what).await;
            assert_eq!(code, StatusCode::OK, "{label}, {what:?}: got {body}");
            let (grant, stored) = enrolled_key(&db.pool, &what.secret(&body)).await;
            assert_eq!(grant, what.kind_set(), "{label}, {what:?}");
            assert_eq!(stored, None, "{label}, {what:?}: got {stored:?}");
        }
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_short_lived_minted_key_enrolls_a_permanent_key() {
    let name = "a_short_lived_minted_key_enrolls_a_permanent_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &USER).await;
    let mint = json!({ "label": "device: spoof", "expires_at": Utc::now() + Duration::days(1) });
    let uri = format!("/users/{me}/tokens");
    let (code, minted) = call(&db.state, &session.token, Method::POST, &uri, Some(mint)).await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    let child = minted["token"].as_str().expect("a minted token").to_owned();

    for what in Enrolled::BOTH {
        let (code, body) = enroll_permanent(&db.state, &child, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (_, stored) = enrolled_key(&db.pool, &what.secret(&body)).await;
        assert_eq!(stored, None, "{what:?}: got {stored:?}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_session_narrower_than_its_owner_enrolls_only_what_it_holds() {
    let name = "a_session_narrower_than_its_owner_enrolls_only_what_it_holds";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll_permanent(&db.state, &session.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (grant, stored) = enrolled_key(&db.pool, &what.secret(&body)).await;
        assert_eq!(grant, ["read"], "{what:?}: a read+enroll session enrolled {grant:?}");
        assert_eq!(stored, None, "{what:?}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn me_says_any_persons_credential_holding_enroll_enrolls_permanently() {
    let name = "me_says_any_persons_credential_holding_enroll_enrolls_permanently";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let full = passkey_session(&db.pool, me, &USER).await;
    let narrow = passkey_session(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    let delegated = key(&db.pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;
    let reader = key(&db.pool, me, &[Scope::Read], None).await;

    for (token, wanted) in [
        (&full.token, true),
        (&narrow.token, true),
        (&delegated.token, true),
        (&reader.token, false),
    ] {
        let (code, body) = call(&db.state, token, Method::GET, "/me", None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(body["can_provision"], json!(wanted), "{body}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn me_reports_the_key_expiry_and_whether_it_holds_the_whole_ceiling() {
    let name = "me_reports_the_key_expiry_and_whether_it_holds_the_whole_ceiling";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let full = passkey_session(&db.pool, me, &USER).await;
    let narrow = passkey_session(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    let minted = key(&db.pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;
    let lasting = key(&db.pool, me, &USER, None).await;

    for (token, id, sign_in, full_scopes) in [
        (&full.token, full.id, true, true),
        (&narrow.token, narrow.id, true, false),
        (&minted.token, minted.id, true, true),
        (&lasting.token, lasting.id, true, true),
    ] {
        let (code, body) = call(&db.state, token, Method::GET, "/me", None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(body["sign_in"], json!(sign_in), "{body}");
        assert_eq!(body["full_scopes"], json!(full_scopes), "{body}");
        let stored = expiry_of(&db.pool, id).await;
        assert_eq!(returned_expiry(&json!({ "expires_at": body["key_expires_at"] })), stored);
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_enroller_narrowed_mid_flight_enrolls_only_what_it_still_holds() {
    let name = "an_enroller_narrowed_mid_flight_enrolls_only_what_it_still_holds";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let enroller = key(&db.pool, me, &USER, None).await;

    for what in Enrolled::BOTH {
        replace_key_scopes(
            &mut db.pool.acquire().await.unwrap(),
            enroller.id,
            &Grant::fixture(USER, None),
        )
        .await
        .unwrap();
        let (mut lock, holder) = hold_user(&db.pool, me).await;
        let request = spawn_enroll(&db.state, &enroller.token, what);
        wait_behind(&db.url, holder).await;
        replace_key_scopes(
            &mut lock,
            enroller.id,
            &Grant::fixture([Scope::Read, Scope::Enroll], None),
        )
        .await
        .unwrap();
        lock.commit().await.unwrap();

        let (code, body) = request.await.unwrap();
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (grant, _) = enrolled_key(&db.pool, &what.secret(&body)).await;
        assert!(
            grant.iter().all(|s| s == "read" || s == "enroll"),
            "{what:?}: an enroller narrowed to read+enroll mid-flight enrolled {grant:?}"
        );
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_enroller_revoked_mid_flight_enrolls_nothing() {
    let name = "an_enroller_revoked_mid_flight_enrolls_nothing";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;

    for what in Enrolled::BOTH {
        let enroller = key(&db.pool, me, &USER, None).await;
        let (mut lock, holder) = hold_user(&db.pool, me).await;
        let request = spawn_enroll(&db.state, &enroller.token, what);
        wait_behind(&db.url, holder).await;
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
            .bind(enroller.id)
            .execute(&mut *lock)
            .await
            .unwrap();
        lock.commit().await.unwrap();

        let (code, body) = request.await.unwrap();
        assert!(!code.is_success(), "{what:?}: a key revoked mid-flight enrolled: {code} {body}");
    }
    assert_eq!(enrolled_count(&db.pool, me).await, 0, "nothing was enrolled");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_holds_no_more_than_its_approver_still_does() {
    let name = "a_device_login_holds_no_more_than_its_approver_still_does";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let approver = primary_key(&db.pool, me).await;
    let (device_code, user_code) = pending_device_login(&db.pool).await;
    approve(&db.state, &approver, &user_code).await;

    let narrow = Grant::fixture([Scope::Read], None);
    replace_key_scopes(&mut db.pool.acquire().await.unwrap(), approver.id, &narrow).await.unwrap();
    assert_eq!(grant_of(&db.pool, approver.id).await, ["read"]);
    let token = poll_once(&db.state, device_code).await.token.expect("the device key");
    let grant = device_grant(&db.pool, &token).await;
    assert_eq!(grant, names(&[Scope::Read]), "the approver now holds only read: {grant:?}");
    assert_eq!(kind_of(&db.pool, &token).await, "device", "still a sign-in, narrowed");
    cleanup(&db.pool, &[me]).await;
}

async fn advertised(db: &Db, what: Enrolled, secret: String) -> DateTime<Utc> {
    let request = Json(DaemonAuthRequest { machine_key: secret });
    let response = match what {
        Enrolled::Machine => {
            cctui_server_sessions::routes::daemon::auth(State(db.state.clone()), request)
                .await
                .map_err(|(code, _)| code)
        }
        Enrolled::Dispatcher => {
            cctui_server_dispatch::targets::dispatcher::auth(State(db.state.clone()), request)
                .await
                .map_err(|e| axum::response::IntoResponse::into_response(e).status())
        }
    };
    response.expect("the enrolled key authenticates").expires_at
}

#[tokio::test]
async fn auth_never_advertises_a_session_past_the_key_it_returns() {
    let name = "auth_never_advertises_a_session_past_the_key_it_returns";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let primary = key(&db.pool, me, &USER, None).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&db.state, &primary.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let ceiling: DateTime<Utc> = sqlx::query_scalar(
            "UPDATE auth_keys SET expires_at = now() + interval '1 hour' WHERE key_hash = $1 \
             RETURNING expires_at",
        )
        .bind(sha256_hex(&what.secret(&body)))
        .fetch_one(&db.pool)
        .await
        .unwrap();
        let at = advertised(&db, what, what.secret(&body)).await;
        assert!(at <= ceiling, "{what:?}: a key ending at {ceiling} was advertised until {at}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn auth_for_a_permanent_key_still_advertises_a_day() {
    let name = "auth_for_a_permanent_key_still_advertises_a_day";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let primary = key(&db.pool, me, &USER, None).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&db.state, &primary.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let at = advertised(&db, what, what.secret(&body)).await;
        assert!(at > Utc::now() + Duration::hours(23), "{what:?}: {at}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_claim_queues_on_the_owner_before_locking_the_approver_key() {
    let name = "a_device_claim_queues_on_the_owner_before_locking_the_approver_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let approver = primary_key(&db.pool, me).await;
    let (device_code, user_code) = pending_device_login(&db.pool).await;
    approve(&db.state, &approver, &user_code).await;

    let (mut lock, holder) = hold_user(&db.pool, me).await;
    let state = db.state.clone();
    let claim = tokio::spawn(async move { poll_once(&state, device_code).await });
    wait_behind(&db.url, holder).await;
    let approver_key = sqlx::query("SELECT id FROM auth_keys WHERE id = $1 FOR UPDATE")
        .bind(approver.id)
        .execute(&mut *lock)
        .await;
    assert!(
        approver_key.is_ok(),
        "the claim held the approver key while queued on its owner, a users → auth_keys \
         locker deadlocked against it: {approver_key:?}"
    );
    lock.commit().await.unwrap();

    let polled = claim.await.expect("the claim was not aborted as a deadlock victim");
    let token = polled.token.expect("the approved device gets its key");
    assert_eq!(kind_of(&db.pool, &token).await, "device");
    cleanup(&db.pool, &[me]).await;
}

fn with_passkeys(db: &Db) -> AppState {
    let mut state = db.state.clone();
    let passkeys = cctui_server_accounts::relying_party::build(
        "https://cctui.example.com",
        None,
        &[],
        db.pool.clone(),
        b"test",
    )
    .expect("relying party");
    state.passkeys = Some(std::sync::Arc::new(passkeys));
    state
}

async fn browser_sign_in(state: &AppState, token: &str) {
    let response = login(
        State(state.clone()),
        HeaderMap::new(),
        Json(LoginRequest { token: token.to_owned() }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT, "the browser sign-in is accepted");
}

async fn by_cookie(state: &AppState, token: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state.clone());
    let request = Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::COOKIE, format!("{AUTH_COOKIE}={token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn register(state: &AppState, token: &str) -> [(StatusCode, Value); 2] {
    let started = by_cookie(state, token, "/passkeys/register/start", json!({})).await;
    let bogus = json!({ "ceremony": "none", "credential": {} });
    let finished = by_cookie(state, token, "/passkeys/register/finish", bogus).await;
    [started, finished]
}

#[tokio::test]
async fn a_key_narrower_than_its_owner_cannot_add_a_passkey() {
    let name = "a_key_narrower_than_its_owner_cannot_add_a_passkey";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let me = seed_user(&db.pool, &USER).await;
    let narrowed = key(&db.pool, me, &[Scope::Read, Scope::Spawn], None).await;
    let narrowed_session = passkey_session(&db.pool, me, &[Scope::Read]).await;

    for (key, label) in [(&narrowed, "narrowed key"), (&narrowed_session, "narrowed session")] {
        browser_sign_in(&state, &key.token).await;
        for (step, (code, body)) in
            ["start", "finish"].into_iter().zip(register(&state, &key.token).await)
        {
            assert_eq!(code, StatusCode::FORBIDDEN, "{label}, register {step}: {body}");
        }
    }
    let passkeys: i64 =
        sqlx::query_scalar("SELECT count(*) FROM webauthn_credentials WHERE user_id = $1")
            .bind(me)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(passkeys, 0, "no passkey was registered");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn any_key_holding_the_whole_ceiling_signed_in_to_the_browser_may_add_a_passkey() {
    let name = "any_key_holding_the_whole_ceiling_signed_in_to_the_browser_may_add_a_passkey";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let me = seed_user(&db.pool, &USER).await;
    let primary = primary_key(&db.pool, me).await;
    let session = passkey_session(&db.pool, me, &USER).await;
    let minted = mint(&db, me, &session, Some(Utc::now() + Duration::hours(1))).await;
    let lasting = key(&db.pool, me, &USER, None).await;
    let device = device_login(&db.state, &db.pool, &lasting).await;

    for (token, label) in [
        (&primary.token, "primary key"),
        (&minted.token, "minted 1-hour key"),
        (&lasting.token, "permanent minted key"),
        (&device, "device login"),
    ] {
        browser_sign_in(&state, token).await;
        let [(started, options), (finished, body)] = register(&state, token).await;
        assert_eq!(started, StatusCode::OK, "{label}, register start: {options}");
        assert!(options["ceremony"].is_string(), "{label}: {options}");
        assert_eq!(finished, StatusCode::BAD_REQUEST, "{label}, past the gate: {body}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_claim_racing_a_user_purge_answers_expired() {
    let name = "a_device_claim_racing_a_user_purge_answers_expired";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let approver = primary_key(&db.pool, me).await;
    let (device_code, user_code) = pending_device_login(&db.pool).await;
    approve(&db.state, &approver, &user_code).await;

    let (mut purge, holder) = hold_user(&db.pool, me).await;
    let state = db.state.clone();
    let claim = tokio::spawn(async move { poll_once(&state, device_code).await });
    wait_behind(&db.url, holder).await;
    let purged = sqlx::query("DELETE FROM users WHERE id = $1").bind(me).execute(&mut *purge).await;
    assert!(
        purged.is_ok(),
        "the claim held its request while queued on the owner, and a purge cascading \
         users → device_auth_requests deadlocked against it: {purged:?}"
    );
    purge.commit().await.unwrap();

    let polled = claim.await.expect("the claim was not aborted as a deadlock victim");
    assert_eq!(polled.status, cctui_proto::api::device_auth::DeviceAuthStatus::Expired);
    assert!(polled.token.is_none(), "a purged user's device got a key");
}

async fn passkey(pool: &sqlx::PgPool, uid: Uuid) -> (Uuid, Key) {
    let passkey_id: Uuid = sqlx::query_scalar(
        "INSERT INTO webauthn_credentials (user_id, credential_id, passkey, label) \
         VALUES ($1, gen_random_uuid()::text::bytea, '{}', 'provisioning') RETURNING id",
    )
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap();
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("passkey: provisioning"),
        kind: "passkey",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: Some(passkey_id),
    };
    let grant = Grant::fixture(USER, Some(Utc::now() + Duration::days(30)));
    let id = register_key(pool, new, grant).await.unwrap();
    (passkey_id, Key { token, id })
}

async fn issued_worker(pool: &sqlx::PgPool, uid: Uuid, issuer: Uuid) -> String {
    let worker = cctui_server_kernel::auth::machine_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&worker),
        key_preview: None,
        label: Some("worker"),
        kind: "ephemeral",
        machine_id: None,
        dispatcher_id: None,
        session_id: Some("provisioning-issued"),
        passkey_id: None,
    };
    let grant = Grant::fixture([Scope::Read], Some(Utc::now() + Duration::hours(1)));
    let id = register_key(pool, new, grant).await.unwrap();
    cctui_server_kernel::key_authority::bind_worker_issuer(pool, id, issuer).await.unwrap();
    worker
}

#[tokio::test]
async fn logging_out_of_a_passkey_session_drops_its_cached_workers() {
    let name = "logging_out_of_a_passkey_session_drops_its_cached_workers";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let (_, session) = passkey(&db.pool, me).await;
    let worker = issued_worker(&db.pool, me, session.id).await;
    let auth = db.state.auth_config().clone();
    assert!(auth.validate(&worker).await.is_some(), "the worker is cached while live");

    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, format!("{AUTH_COOKIE}={}", session.token).parse().unwrap());
    let response =
        cctui_server_accounts::routes::auth::logout(State(db.state.clone()), headers).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        auth.validate(&worker).await.is_none(),
        "a cached worker outlived the passkey session that issued it"
    );
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn removing_a_passkey_drops_the_workers_its_sessions_issued() {
    let name = "removing_a_passkey_drops_the_workers_its_sessions_issued";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let me = seed_user(&db.pool, &USER).await;
    let primary = primary_key(&db.pool, me).await;
    let (passkey_id, session) = passkey(&db.pool, me).await;
    let worker = issued_worker(&db.pool, me, session.id).await;
    let auth = state.auth_config().clone();
    assert!(auth.validate(&worker).await.is_some(), "the worker is cached while live");

    let uri = format!("/passkeys/{passkey_id}");
    let (code, out) = call(&state, &primary.token, Method::DELETE, &uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert!(
        auth.validate(&worker).await.is_none(),
        "a cached worker outlived the removed passkey's session that issued it"
    );
    cleanup(&db.pool, &[me]).await;
}

async fn passkey_stored(pool: &sqlx::PgPool, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM webauthn_credentials WHERE id = $1)")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_admin_removes_their_own_passkey_only_with_the_whole_ceiling() {
    let name = "an_admin_removes_their_own_passkey_only_with_the_whole_ceiling";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let ceiling = [USER.as_slice(), &[Scope::Admin]].concat();
    let me = seed_user(&db.pool, &ceiling).await;
    let other = seed_user(&db.pool, &USER).await;
    let narrow = key(&db.pool, me, &[Scope::Admin, Scope::Read], None).await;
    let full = key(&db.pool, me, &ceiling, None).await;
    let auth = state.auth_config().clone();
    let remove = |by: &Key, owner: Uuid, passkey: Uuid| {
        let (state, token) = (state.clone(), by.token.clone());
        async move {
            let uri = format!("/admin/users/{owner}/passkeys/{passkey}");
            call(&state, &token, Method::DELETE, &uri, None).await
        }
    };

    let (mine, session) = passkey(&db.pool, me).await;
    for (code, body) in [remove(&narrow, me, mine).await, {
        let uri = format!("/passkeys/{mine}");
        call(&state, &narrow.token, Method::DELETE, &uri, None).await
    }] {
        assert_eq!(code, StatusCode::FORBIDDEN, "a narrow admin key on its own account: {body}");
    }
    assert!(passkey_stored(&db.pool, mine).await, "the refused removal dropped the passkey");
    assert!(auth.validate(&session.token).await.is_some(), "the refused removal ended a sign-in");

    let (code, body) = remove(&full, me, mine).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "a whole-ceiling key on its own account: {body}");
    assert!(!passkey_stored(&db.pool, mine).await);

    let (theirs, _) = passkey(&db.pool, other).await;
    let (code, body) = remove(&narrow, other, theirs).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "an admin on another owner's account: {body}");
    assert!(!passkey_stored(&db.pool, theirs).await);
    cleanup(&db.pool, &[me, other]).await;
}

#[tokio::test]
async fn a_passkey_is_removed_only_while_the_remover_holds_the_whole_ceiling() {
    let name = "a_passkey_is_removed_only_while_the_remover_holds_the_whole_ceiling";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let ceiling = [USER.as_slice(), &[Scope::Admin]].concat();
    let me = seed_user(&db.pool, &ceiling).await;
    let (mine, session) = passkey(&db.pool, me).await;

    for route in [format!("/passkeys/{mine}"), format!("/admin/users/{me}/passkeys/{mine}")] {
        let remover = key(&db.pool, me, &ceiling, None).await;
        let (mut lock, holder) = hold_user(&db.pool, me).await;
        let removal = {
            let (state, token) = (state.clone(), remover.token.clone());
            tokio::spawn(async move { call(&state, &token, Method::DELETE, &route, None).await })
        };
        wait_behind(&db.url, holder).await;
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
            .bind(remover.id)
            .execute(&mut *lock)
            .await
            .unwrap();
        lock.commit().await.unwrap();
        let (code, body) = removal.await.unwrap();
        assert_eq!(code, StatusCode::FORBIDDEN, "a remover revoked mid-removal: {body}");
        assert!(passkey_stored(&db.pool, mine).await, "the revoked remover dropped the passkey");
    }
    let auth = state.auth_config().clone();
    assert!(auth.validate(&session.token).await.is_some(), "a refused removal ended a sign-in");
    cleanup(&db.pool, &[me]).await;
}
