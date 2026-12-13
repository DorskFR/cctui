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
async fn a_passkey_session_holding_the_ceiling_enrolls_a_permanent_key_on_request() {
    let name = "a_passkey_session_holding_the_ceiling_enrolls_a_permanent_key_on_request";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &USER).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll_permanent(&db.state, &session.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (grant, stored) = enrolled_key(&db.pool, &what.secret(&body)).await;
        assert_eq!(grant, what.kind_set(), "{what:?}");
        assert_eq!(stored, None, "{what:?}: a permanent key was asked for, got {stored:?}");
        assert_eq!(returned_expiry(&body), None, "{what:?}");
    }
    let (code, body) = enroll(&db.state, &session.token, Enrolled::Dispatcher).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(
        returned_expiry(&body).is_some(),
        "without the flag the session's expiry still applies"
    );
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_approved_by_a_sign_in_enrolls_a_permanent_key_on_request() {
    let name = "a_device_login_approved_by_a_sign_in_enrolls_a_permanent_key_on_request";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let primary = primary_key(&db.pool, me).await;
    let session = passkey_session(&db.pool, me, &USER).await;

    for (approver, label) in [(&primary, "primary key"), (&session, "passkey session")] {
        let device = device_login(&db.state, &db.pool, approver).await;
        assert_eq!(kind_of(&db.pool, &device).await, "device", "approved by the {label}");
        let (code, body) = enroll_permanent(&db.state, &device, Enrolled::Machine).await;
        assert_eq!(code, StatusCode::OK, "approved by the {label}: {body}");
        let (_, stored) = enrolled_key(&db.pool, &Enrolled::Machine.secret(&body)).await;
        assert_eq!(stored, None, "approved by the {label}: asked permanent, got {stored:?}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_approved_by_a_delegated_key_cannot_enroll_a_permanent_key() {
    let name = "a_device_login_approved_by_a_delegated_key_cannot_enroll_a_permanent_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &USER).await;
    let minted = mint(&db, me, &session, Some(Utc::now() + Duration::days(1))).await;
    let lasting = key(&db.pool, me, &USER, None).await;

    for (approver, label) in [(&minted, "minted 1-day key"), (&lasting, "permanent delegated key")]
    {
        let device = device_login(&db.state, &db.pool, approver).await;
        assert_eq!(kind_of(&db.pool, &device).await, "user", "approved by a {label}");
        let device_id = key_id(&db.pool, &device).await;
        let (expiry, approver_expiry) =
            (expiry_of(&db.pool, device_id).await, expiry_of(&db.pool, approver.id).await);
        assert!(expiry.is_some(), "approved by a {label}: the device key never expires");
        assert!(
            approver_expiry.is_none_or(|end| expiry.is_some_and(|at| at <= end)),
            "approved by a {label}: {expiry:?} outlives {approver_expiry:?}"
        );
        assert_eq!(device_grant(&db.pool, &device).await, names(&USER), "{label}");
        for what in Enrolled::BOTH {
            let (code, body) = enroll_permanent(&db.state, &device, what).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{label}, {what:?}: got {body}");
        }
    }
    assert_eq!(enrolled_count(&db.pool, me).await, 0, "nothing was enrolled");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_delegated_key_cannot_enroll_a_permanent_key_even_labelled_as_a_device() {
    let name = "a_delegated_key_cannot_enroll_a_permanent_key_even_labelled_as_a_device";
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
        assert_eq!(code, StatusCode::FORBIDDEN, "{what:?}: a delegated key got {body}");
    }
    assert_eq!(enrolled_count(&db.pool, me).await, 0, "nothing was enrolled");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_session_narrower_than_its_owner_cannot_enroll_a_permanent_key() {
    let name = "a_session_narrower_than_its_owner_cannot_enroll_a_permanent_key";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll_permanent(&db.state, &session.token, what).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{what:?}: a narrowed session got {body}");
    }
    assert_eq!(enrolled_count(&db.pool, me).await, 0, "nothing was enrolled");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn me_says_whether_the_credential_may_enroll_permanently() {
    let name = "me_says_whether_the_credential_may_enroll_permanently";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let full = passkey_session(&db.pool, me, &USER).await;
    let narrow = passkey_session(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    let delegated = key(&db.pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;

    for (token, wanted) in [(&full.token, true), (&narrow.token, false), (&delegated.token, false)]
    {
        let (code, body) = call(&db.state, token, Method::GET, "/me", None).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(body["can_provision"], json!(wanted), "{body}");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn me_reports_the_key_expiry_and_which_provisioning_condition_fails() {
    let name = "me_reports_the_key_expiry_and_which_provisioning_condition_fails";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let full = passkey_session(&db.pool, me, &USER).await;
    let narrow = passkey_session(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    let minted = key(&db.pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;
    let lasting = key(&db.pool, me, &USER, None).await;

    for (token, id, sign_in, full_scopes) in [
        (&full.token, full.id, true, true),
        (&narrow.token, narrow.id, true, false),
        (&minted.token, minted.id, false, true),
        (&lasting.token, lasting.id, false, true),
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
    assert_eq!(
        kind_of(&db.pool, &token).await,
        "user",
        "an approver no longer holding the ceiling issues no sign-in"
    );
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
    let brief = key(&db.pool, me, &USER, Some(Utc::now() + Duration::hours(1))).await;
    let ceiling = expiry_of(&db.pool, brief.id).await.unwrap();

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&db.state, &brief.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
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
async fn a_delegated_key_signed_in_to_the_browser_cannot_add_a_passkey() {
    let name = "a_delegated_key_signed_in_to_the_browser_cannot_add_a_passkey";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let me = seed_user(&db.pool, &USER).await;
    let session = passkey_session(&db.pool, me, &USER).await;
    let minted = mint(&db, me, &session, Some(Utc::now() + Duration::hours(1))).await;
    let lasting = key(&db.pool, me, &USER, None).await;

    for (delegated, label) in
        [(&minted, "minted 1-hour key"), (&lasting, "permanent delegated key")]
    {
        browser_sign_in(&state, &delegated.token).await;
        for (step, (code, body)) in
            ["start", "finish"].into_iter().zip(register(&state, &delegated.token).await)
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
async fn a_primary_key_signed_in_to_the_browser_may_add_its_first_passkey() {
    let name = "a_primary_key_signed_in_to_the_browser_may_add_its_first_passkey";
    let Some(db) = db(name).await else { return };
    let state = with_passkeys(&db);
    let me = seed_user(&db.pool, &USER).await;
    let primary = primary_key(&db.pool, me).await;
    browser_sign_in(&state, &primary.token).await;

    let [(started, options), (finished, body)] = register(&state, &primary.token).await;
    assert_eq!(started, StatusCode::OK, "register start: {options}");
    assert!(options["ceremony"].is_string(), "{options}");
    assert_eq!(finished, StatusCode::BAD_REQUEST, "past the gate to the credential: {body}");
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
