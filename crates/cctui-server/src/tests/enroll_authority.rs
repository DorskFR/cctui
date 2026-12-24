use std::collections::BTreeSet;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use cctui_proto::api::device_auth::{DeviceAuthPoll, DeviceAuthPollRequest, DeviceAuthStatus};
use cctui_server_accounts::routes::device_auth::{PeerAddr, generate_user_code, poll};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::context::KernelContext;
use cctui_server_kernel::key_authority::Grant;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

pub(super) const USER: [Scope; 4] = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Enroll];
pub(super) const MACHINE_KIND: [&str; 3] = ["dispatch", "read", "spawn"];
pub(super) const DISPATCHER_KIND: [&str; 3] = ["dispatch", "read", "spawn"];

pub(super) async fn state(name: &str) -> Option<(sqlx::PgPool, AppState)> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    Some((pool.clone(), AppState::for_test(pool)))
}

pub(super) async fn seed_user(pool: &sqlx::PgPool, ceiling: &[Scope]) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("enroll-authority-{uid}"))
        .bind(format!("not-a-sha-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    set_ceiling(pool, uid, ceiling).await;
    uid
}

pub(super) async fn set_ceiling(pool: &sqlx::PgPool, uid: Uuid, ceiling: &[Scope]) {
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, ceiling).await.unwrap();
}

pub(super) struct Key {
    pub(super) token: String,
    pub(super) id: Uuid,
}

pub(super) async fn key(
    pool: &sqlx::PgPool,
    uid: Uuid,
    scopes: &[Scope],
    expires_at: Option<DateTime<Utc>>,
) -> Key {
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("enroll-authority"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let id =
        register_key(pool, new, Grant::fixture(scopes.iter().copied(), expires_at)).await.unwrap();
    Key { token, id }
}

pub(super) async fn call(
    state: &AppState,
    token: &str,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state.clone());
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |json| Body::from(json.to_string())));
    let response = app.oneshot(request.unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Enrolled {
    Machine,
    Dispatcher,
}

impl Enrolled {
    pub(super) const BOTH: [Self; 2] = [Self::Machine, Self::Dispatcher];

    pub(super) fn request(self) -> (&'static str, Value) {
        let name = format!("enroll-authority-{}", Uuid::new_v4());
        match self {
            Self::Machine => ("/enroll", json!({ "hostname": name })),
            Self::Dispatcher => ("/dispatcher/enroll", json!({ "name": name, "kind": "http" })),
        }
    }

    pub(super) fn secret(self, body: &Value) -> String {
        let field = match self {
            Self::Machine => "machine_key",
            Self::Dispatcher => "dispatcher_key",
        };
        body[field].as_str().unwrap_or_else(|| panic!("{self:?}: no {field} in {body}")).to_owned()
    }

    pub(super) const fn kind_set(self) -> &'static [&'static str] {
        match self {
            Self::Machine => &MACHINE_KIND,
            Self::Dispatcher => &DISPATCHER_KIND,
        }
    }
}

pub(super) async fn enroll(
    state: &AppState,
    enroller: &str,
    what: Enrolled,
) -> (StatusCode, Value) {
    let (uri, body) = what.request();
    call(state, enroller, Method::POST, uri, Some(body)).await
}

pub(super) async fn enrolled_key(
    pool: &sqlx::PgPool,
    token: &str,
) -> (Vec<String>, Option<DateTime<Utc>>) {
    let (id, expires_at): (Uuid, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT id, expires_at FROM auth_keys WHERE key_hash = $1")
            .bind(sha256_hex(token))
            .fetch_one(pool)
            .await
            .expect("the enrolled key is registered");
    (grant_of(pool, id).await, expires_at)
}

pub(super) async fn grant_of(pool: &sqlx::PgPool, key_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT scope FROM key_acls WHERE key_id = $1 ORDER BY scope")
        .bind(key_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

pub(super) async fn expiry_of(pool: &sqlx::PgPool, key_id: Uuid) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE id = $1")
        .bind(key_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) fn returned_expiry(body: &Value) -> Option<DateTime<Utc>> {
    serde_json::from_value(body["expires_at"].clone()).unwrap_or(None)
}

pub(super) async fn cleanup(pool: &sqlx::PgPool, users: &[Uuid]) {
    for uid in users {
        sqlx::query("DELETE FROM dispatchers WHERE user_id = $1")
            .bind(uid)
            .execute(pool)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
    }
}

#[tokio::test]
async fn a_read_enroll_key_enrolls_nothing_wider_than_itself() {
    let name = "a_read_enroll_key_enrolls_nothing_wider_than_itself";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let enroller = key(&pool, me, &[Scope::Read, Scope::Enroll], None).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &enroller.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (grant, _) = enrolled_key(&pool, &what.secret(&body)).await;
        let wanted: Vec<&str> =
            what.kind_set().iter().copied().filter(|s| ["read", "enroll"].contains(s)).collect();
        assert_eq!(grant, wanted, "{what:?}: a read+enroll key enrolled a key holding {grant:?}");
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_one_day_key_enrolls_a_permanent_key() {
    let name = "a_one_day_key_enrolls_a_permanent_key";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let enroller =
        key(&pool, me, &[Scope::Read, Scope::Enroll], Some(Utc::now() + Duration::days(1))).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &enroller.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (_, stored) = enrolled_key(&pool, &what.secret(&body)).await;
        assert_eq!(stored, None, "{what:?}: a 1-day key enrolled a key expiring at {stored:?}");
        assert_eq!(returned_expiry(&body), None, "{what:?}");
    }
    cleanup(&pool, &[me]).await;
}

/// What the web client's enroll card does: a key with a machine's scopes plus
/// `enroll`, good for a quarter of an hour.
#[tokio::test]
async fn the_enroll_cards_token_makes_one_users_machine_and_then_expires() {
    let name = "the_enroll_cards_token_makes_one_users_machine_and_then_expires";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let other = seed_user(&pool, &USER).await;
    let sign_in = key(&pool, me, &USER, None).await;
    let expires = Utc::now() + Duration::minutes(15);
    let ask = json!({
        "label": "Enroll a machine",
        "scopes": ["read", "spawn", "dispatch", "enroll"],
        "expires_at": expires,
    });

    let foreign = format!("/users/{other}/keys");
    let (code, body) =
        call(&state, &sign_in.token, Method::POST, &foreign, Some(ask.clone())).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "another user's account: {body}");

    let own = format!("/users/{me}/keys");
    let (code, body) = call(&state, &sign_in.token, Method::POST, &own, Some(ask)).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert!(returned_expiry(&body).is_some_and(|at| at <= expires + Duration::seconds(1)));
    let token = body["key"].as_str().unwrap().to_owned();

    let (code, body) = enroll(&state, &token, Enrolled::Machine).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let (grant, stored) = enrolled_key(&pool, &Enrolled::Machine.secret(&body)).await;
    assert_eq!(grant, MACHINE_KIND, "the machine can do all a machine may");
    assert_eq!(stored, None, "and stays enrolled when the token is gone");
    let owner: Uuid = sqlx::query_scalar("SELECT user_id FROM machines WHERE id = $1::uuid")
        .bind(body["machine_id"].as_str().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(owner, me);

    sqlx::query(
        "UPDATE auth_keys SET expires_at = now() - interval '1 second' WHERE key_hash = $1",
    )
    .bind(sha256_hex(&token))
    .execute(&pool)
    .await
    .unwrap();
    let later = AppState::for_test(pool.clone());
    let (code, _) = enroll(&later, &token, Enrolled::Machine).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED, "an expired token enrolls nothing");
    cleanup(&pool, &[me, other]).await;
}

#[tokio::test]
async fn an_expiring_admin_session_enrolls_a_permanent_key_within_the_kind() {
    let name = "an_expiring_admin_session_enrolls_a_permanent_key_within_the_kind";
    let Some((pool, state)) = state(name).await else { return };
    let admin = seed_user(&pool, &Scope::all()).await;
    let session = key(&pool, admin, &Scope::all(), Some(Utc::now() + Duration::hours(12))).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &session.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (grant, stored) = enrolled_key(&pool, &what.secret(&body)).await;
        assert_eq!(grant, what.kind_set(), "{what:?}: an admin is held to kind ∩ ceiling");
        assert_eq!(stored, None, "{what:?}: an admin's 12-hour session enrolled {stored:?}");
        assert_eq!(returned_expiry(&body), None, "{what:?}");
    }
    cleanup(&pool, &[admin]).await;
}

#[tokio::test]
async fn an_expired_dispatcher_key_no_longer_authenticates() {
    use cctui_proto::api::DaemonAuthRequest;

    let name = "an_expired_dispatcher_key_no_longer_authenticates";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let primary = key(&pool, me, &USER, None).await;
    let (code, body) = enroll(&state, &primary.token, Enrolled::Dispatcher).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let secret = Enrolled::Dispatcher.secret(&body);

    let auth = |machine_key: String| {
        cctui_server_dispatch::targets::dispatcher::auth(
            State(state.clone()),
            Json(DaemonAuthRequest { machine_key }),
        )
    };
    assert!(auth(secret.clone()).await.is_ok(), "a live dispatcher key authenticates");

    sqlx::query(
        "UPDATE auth_keys SET expires_at = now() - interval '1 second' WHERE key_hash = $1",
    )
    .bind(sha256_hex(&secret))
    .execute(&pool)
    .await
    .unwrap();
    let refused =
        auth(secret).await.err().map(|e| axum::response::IntoResponse::into_response(e).status());
    assert_eq!(
        refused,
        Some(StatusCode::UNAUTHORIZED),
        "an expired dispatcher key still opens a socket"
    );
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_permanent_primary_key_enrolls_a_permanent_key_with_the_kind_set() {
    let name = "a_permanent_primary_key_enrolls_a_permanent_key_with_the_kind_set";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let primary = key(&pool, me, &USER, None).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &primary.token, what).await;
        assert_eq!(code, StatusCode::OK, "{what:?}: {body}");
        let (grant, stored) = enrolled_key(&pool, &what.secret(&body)).await;
        assert_eq!(grant, what.kind_set(), "{what:?}");
        assert_eq!(stored, None, "{what:?}: a permanent enroller enrolls a permanent key");
        assert_eq!(returned_expiry(&body), None, "{what:?}");
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn enrolling_without_the_enroll_scope_is_refused() {
    let name = "enrolling_without_the_enroll_scope_is_refused";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let wide = key(&pool, me, &[Scope::Read, Scope::Spawn, Scope::Dispatch], None).await;

    for what in Enrolled::BOTH {
        let (code, body) = enroll(&state, &wide.token, what).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{what:?}: {body}");
    }
    let enrolled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE user_id = $1 AND kind IN ('machine', 'dispatcher')",
    )
    .bind(me)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(enrolled, 0, "no key was minted");
    cleanup(&pool, &[me]).await;
}

pub(super) async fn pending_device_login(pool: &sqlx::PgPool) -> (String, String) {
    let device_code = mint_secret();
    let user_code = generate_user_code();
    sqlx::query(
        "INSERT INTO device_auth_requests (device_code_hash, user_code, client_name, expires_at) \
         VALUES ($1, $2, 'enroll-authority', now() + interval '10 minutes')",
    )
    .bind(sha256_hex(&device_code))
    .bind(&user_code)
    .execute(pool)
    .await
    .unwrap();
    (device_code, user_code)
}

pub(super) async fn approve(state: &AppState, approver: &Key, user_code: &str) {
    let uri = format!("/auth/device/{user_code}/decision");
    let decision = Some(json!({ "approve": true }));
    let (code, out) = call(state, &approver.token, Method::POST, &uri, decision).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "the approval is recorded: {out}");
}

pub(super) async fn poll_once(state: &AppState, device_code: String) -> DeviceAuthPoll {
    let request = DeviceAuthPollRequest { device_code };
    let Json(polled) = poll(State(state.clone()), PeerAddr(None), HeaderMap::new(), Json(request))
        .await
        .expect("the poll is answered");
    polled
}

pub(super) async fn device_grant(pool: &sqlx::PgPool, token: &str) -> BTreeSet<String> {
    let id: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .expect("the device key is registered");
    grant_of(pool, id).await.into_iter().collect()
}

pub(super) async fn device_keys(pool: &sqlx::PgPool, uid: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM auth_keys WHERE user_id = $1 AND label LIKE 'device:%'",
    )
    .bind(uid)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(super) fn names(scopes: &[Scope]) -> BTreeSet<String> {
    scopes.iter().map(|s| s.as_str().to_owned()).collect()
}

#[tokio::test]
async fn a_ceiling_raised_after_approval_does_not_reach_the_device() {
    let name = "a_ceiling_raised_after_approval_does_not_reach_the_device";
    let Some((pool, state)) = state(name).await else { return };
    let held = [Scope::Read, Scope::Spawn, Scope::Dispatch];
    let me = seed_user(&pool, &held).await;
    let approver = key(&pool, me, &held, None).await;
    let (device_code, user_code) = pending_device_login(&pool).await;
    approve(&state, &approver, &user_code).await;

    set_ceiling(&pool, me, &USER).await;
    let polled = poll_once(&state, device_code).await;
    let token = polled.token.expect("the approved device gets its key");
    let grant = device_grant(&pool, &token).await;
    assert_eq!(grant, names(&held), "the device holds a scope nobody approved: {grant:?}");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_ceiling_lowered_after_approval_narrows_the_device() {
    let name = "a_ceiling_lowered_after_approval_narrows_the_device";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let approver = key(&pool, me, &USER, None).await;
    let (device_code, user_code) = pending_device_login(&pool).await;
    approve(&state, &approver, &user_code).await;

    set_ceiling(&pool, me, &[Scope::Read]).await;
    let polled = poll_once(&state, device_code).await;
    let token = polled.token.expect("the approved device gets its key");
    assert_eq!(device_grant(&pool, &token).await, names(&[Scope::Read]));
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_approved_by_a_since_revoked_key_is_not_issued() {
    let name = "a_device_login_approved_by_a_since_revoked_key_is_not_issued";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let approver = key(&pool, me, &USER, None).await;
    let (device_code, user_code) = pending_device_login(&pool).await;
    approve(&state, &approver, &user_code).await;

    let uri = format!("/users/{me}/keys/{}", approver.id);
    let (code, out) = call(&state, &approver.token, Method::DELETE, &uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "the approver revokes itself: {out}");

    let polled = poll_once(&state, device_code).await;
    assert!(polled.token.is_none(), "a revoked approver's login was issued a key");
    assert!(
        matches!(polled.status, DeviceAuthStatus::Expired | DeviceAuthStatus::Denied),
        "{:?}",
        polled.status
    );
    assert_eq!(device_keys(&pool, me).await, 0, "no device key was minted");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_device_login_approved_by_a_since_expired_key_is_not_issued() {
    let name = "a_device_login_approved_by_a_since_expired_key_is_not_issued";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let approver = key(&pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;
    let (device_code, user_code) = pending_device_login(&pool).await;
    approve(&state, &approver, &user_code).await;

    sqlx::query("UPDATE auth_keys SET expires_at = now() - interval '1 second' WHERE id = $1")
        .bind(approver.id)
        .execute(&pool)
        .await
        .unwrap();
    let polled = poll_once(&state, device_code).await;
    assert!(polled.token.is_none(), "an expired approver's login was issued a key");
    assert_eq!(device_keys(&pool, me).await, 0, "no device key was minted");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_login_approved_without_a_recorded_approver_is_not_issued() {
    let name = "a_login_approved_without_a_recorded_approver_is_not_issued";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let (device_code, user_code) = pending_device_login(&pool).await;
    sqlx::query(
        "UPDATE device_auth_requests SET approved_at = now(), approved_by = $2, \
         approver_expires_at = NULL WHERE user_code = $1",
    )
    .bind(&user_code)
    .bind(me)
    .execute(&pool)
    .await
    .unwrap();

    let polled = poll_once(&state, device_code).await;
    assert!(polled.token.is_none(), "a row with no recorded approver was issued a key");
    assert_eq!(polled.status, DeviceAuthStatus::Expired);
    assert_eq!(device_keys(&pool, me).await, 0, "no device key was minted");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn the_dispatcher_list_shows_when_each_key_expires() {
    let name = "the_dispatcher_list_shows_when_each_key_expires";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let lasting = key(&pool, me, &USER, None).await;

    let mut wanted = Vec::new();
    for ends in [None, Some(Utc::now() + Duration::days(1))] {
        let (code, body) = enroll(&state, &lasting.token, Enrolled::Dispatcher).await;
        assert_eq!(code, StatusCode::OK, "{body}");
        let ends: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE auth_keys SET expires_at = $2 WHERE key_hash = $1 RETURNING expires_at",
        )
        .bind(sha256_hex(&Enrolled::Dispatcher.secret(&body)))
        .bind(ends)
        .fetch_one(&pool)
        .await
        .unwrap();
        wanted.push((body["dispatcher_id"].clone(), ends));
    }

    let (code, list) = call(&state, &lasting.token, Method::GET, "/dispatchers", None).await;
    assert_eq!(code, StatusCode::OK, "{list}");
    for (id, expires_at) in wanted {
        let row = list.as_array().unwrap().iter().find(|r| r["id"] == id).expect("listed");
        assert_eq!(returned_expiry(&json!({ "expires_at": row["key_expires_at"] })), expires_at);
    }
    cleanup(&pool, &[me]).await;
}
