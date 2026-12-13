use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::context::KernelContext;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

const USER: [Scope; 3] = [Scope::Read, Scope::Spawn, Scope::Dispatch];

async fn state(name: &str) -> Option<(sqlx::PgPool, AppState)> {
    let url = cctui_server_kernel::test_support::db_url(name)?;
    let pool = sqlx::PgPool::connect(&url).await.expect("connect test db");
    Some((pool.clone(), AppState::for_test(pool)))
}

async fn seed_user(pool: &sqlx::PgPool, ceiling: &[Scope]) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("key-authority-{uid}"))
        .bind(format!("not-a-sha-{uid}"))
        .execute(pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    cctui_server_kernel::store::acls::set_user_ceiling(&mut conn, uid, ceiling).await.unwrap();
    uid
}

struct Key {
    token: String,
    id: Uuid,
}

async fn key(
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
        label: Some("key-authority"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let id = register_key(
        pool,
        new,
        cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), expires_at),
    )
    .await
    .unwrap();
    Key { token, id }
}

async fn call(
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

async fn live(state: &AppState, token: &str) -> bool {
    let fresh = AppState::for_test(state.pool().clone());
    call(&fresh, token, Method::GET, "/me", None).await.0 == StatusCode::OK
}

async fn expiry_of(pool: &sqlx::PgPool, token: &str) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn grant_of(pool: &sqlx::PgPool, key_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT scope FROM key_acls WHERE key_id = $1 ORDER BY scope")
        .bind(key_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

fn returned_expiry(body: &Value) -> Option<DateTime<Utc>> {
    serde_json::from_value(body["expires_at"].clone()).unwrap_or(None)
}

async fn cleanup(pool: &sqlx::PgPool, users: &[Uuid]) {
    for uid in users {
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
    }
}

#[tokio::test]
async fn a_read_only_key_cannot_revoke_a_more_privileged_sibling() {
    let name = "a_read_only_key_cannot_revoke_a_more_privileged_sibling";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let primary = key(&pool, me, &USER, None).await;
    let reader = key(&pool, me, &[Scope::Read], None).await;

    let uri = format!("/users/{me}/keys/{}", primary.id);
    let (code, body) = call(&state, &reader.token, Method::DELETE, &uri, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a read-only key revoked its owner's full key: {body}");
    assert!(live(&state, &primary.token).await, "the privileged key is still live");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_read_only_key_can_revoke_itself() {
    let name = "a_read_only_key_can_revoke_itself";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let reader = key(&pool, me, &[Scope::Read], None).await;

    let uri = format!("/users/{me}/keys/{}", reader.id);
    let (code, body) = call(&state, &reader.token, Method::DELETE, &uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
    assert!(!live(&state, &reader.token).await);
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn an_expiring_key_revokes_a_non_expiring_sibling_with_the_same_scopes() {
    let name = "an_expiring_key_revokes_a_non_expiring_sibling_with_the_same_scopes";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let lasting = key(&pool, me, &USER, None).await;
    let brief = key(&pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;
    let other = key(&pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;

    let uri = format!("/users/{me}/keys/{}", lasting.id);
    let (code, body) = call(&state, &brief.token, Method::DELETE, &uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "expiry is no condition: {body}");
    assert!(!live(&state, &lasting.token).await);

    let uri = format!("/users/{me}/keys/{}", other.id);
    let (code, body) = call(&state, &brief.token, Method::DELETE, &uri, None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
    cleanup(&pool, &[me]).await;
}

fn mint_routes(me: Uuid, expires_at: Option<DateTime<Utc>>) -> [(String, Value); 2] {
    [
        (
            format!("/users/{me}/keys"),
            json!({ "label": "child", "scopes": ["read"], "expires_at": expires_at }),
        ),
        (format!("/users/{me}/tokens"), json!({ "label": "child", "expires_at": expires_at })),
    ]
}

fn minted_token(body: &Value) -> String {
    body["key"].as_str().or_else(|| body["token"].as_str()).expect("a minted secret").to_owned()
}

#[tokio::test]
async fn a_key_minted_without_an_expiry_never_expires_whatever_its_issuer() {
    let name = "a_key_minted_without_an_expiry_never_expires_whatever_its_issuer";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let issuer = key(&pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;

    for (uri, body) in mint_routes(me, None) {
        let (code, minted) = call(&state, &issuer.token, Method::POST, &uri, Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{uri}: {minted}");
        let stored = expiry_of(&pool, &minted_token(&minted)).await;
        assert_eq!(stored, None, "{uri}: a 1-day key minted a key expiring at {stored:?}");
        assert_eq!(returned_expiry(&minted), stored, "{uri}: the effective expiry is returned");
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_later_expiry_is_kept_past_the_issuers() {
    let name = "a_later_expiry_is_kept_past_the_issuers";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let issuer = key(&pool, me, &USER, Some(Utc::now() + Duration::days(1))).await;
    let wanted = Utc::now() + Duration::days(365);

    for (uri, body) in mint_routes(me, Some(wanted)) {
        let (code, minted) = call(&state, &issuer.token, Method::POST, &uri, Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{uri}: {minted}");
        let stored = expiry_of(&pool, &minted_token(&minted)).await.expect("an expiry");
        assert!((stored - wanted).num_seconds().abs() < 1, "{uri}: {stored} != {wanted}");
        let returned = returned_expiry(&minted).expect("the expiry is returned");
        assert!((returned - stored).num_milliseconds().abs() < 1, "{uri}: {returned} != {stored}");
    }
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn an_earlier_expiry_is_kept_and_a_non_expiring_issuer_sets_any() {
    let name = "an_earlier_expiry_is_kept_and_a_non_expiring_issuer_sets_any";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let issuer = key(&pool, me, &USER, Some(Utc::now() + Duration::days(30))).await;
    let lasting = key(&pool, me, &USER, None).await;
    let wanted = Utc::now() + Duration::days(2);

    for token in [&issuer.token, &lasting.token] {
        for (uri, body) in mint_routes(me, Some(wanted)) {
            let (code, minted) = call(&state, token, Method::POST, &uri, Some(body)).await;
            assert_eq!(code, StatusCode::OK, "{uri}: {minted}");
            let stored = expiry_of(&pool, &minted_token(&minted)).await.expect("an expiry");
            assert!((stored - wanted).num_seconds().abs() < 1, "{uri}: {stored} != {wanted}");
        }
    }
    let (uri, body) = mint_routes(me, None).into_iter().next().unwrap();
    let (code, minted) = call(&state, &lasting.token, Method::POST, &uri, Some(body)).await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    assert_eq!(expiry_of(&pool, &minted_token(&minted)).await, None, "nothing to inherit");
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_mint_never_grants_a_scope_the_issuer_lacks() {
    let name = "a_mint_never_grants_a_scope_the_issuer_lacks";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let reader = key(&pool, me, &[Scope::Read], None).await;

    let wanted = json!({ "label": "wider", "scopes": ["read", "spawn", "dispatch", "admin"] });
    let (code, minted) =
        call(&state, &reader.token, Method::POST, &format!("/users/{me}/keys"), Some(wanted)).await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    let kid: Uuid = serde_json::from_value(minted["id"].clone()).unwrap();
    assert_eq!(grant_of(&pool, kid).await, ["read"]);

    let (code, minted) = call(
        &state,
        &reader.token,
        Method::POST,
        &format!("/users/{me}/tokens"),
        Some(json!({ "label": "wider" })),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{minted}");
    let (code, who) = call(&state, &minted_token(&minted), Method::GET, "/me", None).await;
    assert_eq!(code, StatusCode::OK, "{who}");
    assert_eq!(who["scopes"], json!(["read"]));
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn a_non_admin_key_cannot_edit_any_keys_scopes() {
    let name = "a_non_admin_key_cannot_edit_any_keys_scopes";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let primary = key(&pool, me, &USER, None).await;
    let reader = key(&pool, me, &[Scope::Read], None).await;

    for (target, scopes) in [
        (primary.id, json!(["read"])),
        (primary.id, json!(["read", "spawn", "dispatch", "admin"])),
        (reader.id, json!(["read", "spawn", "dispatch"])),
    ] {
        let uri = format!("/users/{me}/keys/{target}/acls");
        let body = Some(json!({ "scopes": scopes }));
        let (code, out) = call(&state, &reader.token, Method::PATCH, &uri, body).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{uri} {scopes}: {out}");
    }
    assert_eq!(grant_of(&pool, primary.id).await, ["dispatch", "read", "spawn"]);
    assert_eq!(grant_of(&pool, reader.id).await, ["read"]);
    cleanup(&pool, &[me]).await;
}

#[tokio::test]
async fn an_admin_key_acl_edit_stays_within_the_owners_ceiling() {
    let name = "an_admin_key_acl_edit_stays_within_the_owners_ceiling";
    let Some((pool, state)) = state(name).await else { return };
    let admin = seed_user(&pool, &Scope::all()).await;
    let admin_key = key(&pool, admin, &Scope::all(), None).await;
    let owner = seed_user(&pool, &USER).await;
    let target = key(&pool, owner, &[Scope::Read], None).await;

    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn", "admin"] }));
    let (code, out) = call(&state, &admin_key.token, Method::PATCH, &uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(grant_of(&pool, target.id).await, ["read", "spawn"]);
    cleanup(&pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_device_login_lasts_thirty_days_past_a_shorter_lived_approver() {
    use cctui_proto::api::device_auth::DeviceAuthPollRequest;
    use cctui_server_accounts::routes::device_auth::{
        DEVICE_KEY_DAYS, PeerAddr, generate_user_code, poll,
    };

    let name = "a_device_login_lasts_thirty_days_past_a_shorter_lived_approver";
    let Some((pool, state)) = state(name).await else { return };
    let me = seed_user(&pool, &USER).await;
    let approver = key(&pool, me, &[Scope::Read], Some(Utc::now() + Duration::days(1))).await;

    let device_code = mint_secret();
    let user_code = generate_user_code();
    sqlx::query(
        "INSERT INTO device_auth_requests (device_code_hash, user_code, client_name, expires_at) \
         VALUES ($1, $2, 'key-authority', now() + interval '10 minutes')",
    )
    .bind(sha256_hex(&device_code))
    .bind(&user_code)
    .execute(&pool)
    .await
    .unwrap();

    let uri = format!("/auth/device/{user_code}/decision");
    let decision = Some(json!({ "approve": true }));
    let (code, out) = call(&state, &approver.token, Method::POST, &uri, decision).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "a narrowed 1-day key approves: {out}");
    let approved_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT approved_at FROM device_auth_requests WHERE user_code = $1")
            .bind(&user_code)
            .fetch_one(&pool)
            .await
            .unwrap();

    let request = DeviceAuthPollRequest { device_code };
    let Json(polled) =
        poll(State(state.clone()), PeerAddr(None), HeaderMap::new(), Json(request)).await.unwrap();
    let token = polled.token.expect("the approved device gets its key");
    assert_eq!(
        expiry_of(&pool, &token).await,
        Some(approved_at + Duration::days(DEVICE_KEY_DAYS)),
        "the device key is not cut to its approver's day"
    );
    cleanup(&pool, &[me]).await;
}
