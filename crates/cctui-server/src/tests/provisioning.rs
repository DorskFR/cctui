use std::time::Instant;

use axum::Json;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use cctui_proto::api::DaemonAuthRequest;
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::key_authority::{Grant, replace_key_scopes};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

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
async fn a_device_login_enrolls_a_permanent_key_on_request() {
    let name = "a_device_login_enrolls_a_permanent_key_on_request";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let approver = key(&db.pool, me, &USER, None).await;
    let (device_code, user_code) = pending_device_login(&db.pool).await;
    approve(&db.state, &approver, &user_code).await;
    let device = poll_once(&db.state, device_code).await.token.expect("the device key");

    let (code, body) = enroll_permanent(&db.state, &device, Enrolled::Machine).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let (_, stored) = enrolled_key(&db.pool, &Enrolled::Machine.secret(&body)).await;
    assert_eq!(stored, None, "a device login asked for a permanent machine, got {stored:?}");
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
    let approver = key(&db.pool, me, &USER, None).await;
    let (device_code, user_code) = pending_device_login(&db.pool).await;
    approve(&db.state, &approver, &user_code).await;

    let narrow = Grant::fixture([Scope::Read], None);
    replace_key_scopes(&mut db.pool.acquire().await.unwrap(), approver.id, &narrow).await.unwrap();
    assert_eq!(grant_of(&db.pool, approver.id).await, ["read"]);
    let token = poll_once(&db.state, device_code).await.token.expect("the device key");
    let grant = device_grant(&db.pool, &token).await;
    assert_eq!(grant, names(&[Scope::Read]), "the approver now holds only read: {grant:?}");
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
    let approver = key(&db.pool, me, &USER, None).await;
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
    assert!(polled.token.is_some(), "the approved device gets its key: {:?}", polled.status);
    cleanup(&db.pool, &[me]).await;
}
