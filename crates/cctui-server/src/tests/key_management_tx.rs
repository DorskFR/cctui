use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use cctui_server_kernel::auth::{NewKey, Scope, mint_secret, register_key, sha256_hex, user_token};
use cctui_server_kernel::context::KernelContext;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

use crate::state::AppState;

const USER: [Scope; 3] = [Scope::Read, Scope::Spawn, Scope::Dispatch];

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

async fn seed_user(pool: &sqlx::PgPool, ceiling: &[Scope]) -> Uuid {
    let uid = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
        .bind(uid)
        .bind(format!("key-mgmt-tx-{uid}"))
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

/// `last_used_at` is set so the auth layer's touch does not queue on a held row.
async fn key(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> Key {
    let token = user_token(&mint_secret());
    let new = NewKey {
        user_id: uid,
        key_hash: &sha256_hex(&token),
        key_preview: None,
        label: Some("key-mgmt-tx"),
        kind: "user",
        machine_id: None,
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None);
    let id = register_key(pool, new, grant).await.unwrap();
    sqlx::query("UPDATE auth_keys SET last_used_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    Key { token, id }
}

async fn call(
    state: AppState,
    token: String,
    method: Method,
    uri: String,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (api, _, _) = crate::build_api_routes().into_parts();
    let app = api
        .layer(axum::middleware::from_fn(cctui_server_kernel::auth::auth_middleware))
        .layer(axum::Extension(state.auth_config().clone()))
        .with_state(state);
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

async fn live(pool: &sqlx::PgPool, token: &str) -> bool {
    let fresh = AppState::for_test(pool.clone());
    call(fresh, token.to_owned(), Method::GET, "/me".to_owned(), None).await.0 == StatusCode::OK
}

async fn grant_of(pool: &sqlx::PgPool, key_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT scope FROM key_acls WHERE key_id = $1 ORDER BY scope")
        .bind(key_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn cleanup(pool: &sqlx::PgPool, users: &[Uuid]) {
    for uid in users {
        sqlx::query("DELETE FROM users WHERE id = $1").bind(uid).execute(pool).await.ok();
    }
}

async fn hold(
    pool: &sqlx::PgPool,
    keys: &[Uuid],
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    hold_users(pool, &[], keys).await
}

async fn hold_users(
    pool: &sqlx::PgPool,
    users: &[Uuid],
    keys: &[Uuid],
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *tx).await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(users)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM auth_keys WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(keys)
        .execute(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

async fn waiting_behind(probe: &sqlx::PgPool, holder: i32) -> i64 {
    sqlx::query_scalar(
        "WITH RECURSIVE blocked(pid) AS ( \
             SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) \
             UNION \
             SELECT a.pid FROM pg_stat_activity a, blocked b \
             WHERE b.pid = ANY(pg_blocking_pids(a.pid)) \
         ) SELECT count(*) FROM blocked",
    )
    .bind(holder)
    .fetch_one(probe)
    .await
    .unwrap()
}

async fn wait_behind(url: &str, holder: i32) {
    let probe = sqlx::PgPool::connect(url).await.expect("connect test db");
    let deadline = Instant::now() + Duration::from_secs(10);
    while waiting_behind(&probe, holder).await == 0 {
        assert!(Instant::now() < deadline, "the request never queued on the held row");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn spawn_call(
    db: &Db,
    token: &str,
    method: Method,
    uri: String,
    body: Option<Value>,
) -> tokio::task::JoinHandle<(StatusCode, Value)> {
    tokio::spawn(call(db.state.clone(), token.to_owned(), method, uri, body))
}

#[tokio::test]
async fn a_revoke_is_refused_when_the_target_is_widened_past_the_caller_mid_flight() {
    let name = "a_revoke_is_refused_when_the_target_is_widened_past_the_caller_mid_flight";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read]).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[caller.id, sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    let wide =
        cctui_server_kernel::key_authority::Grant::fixture([Scope::Read, Scope::Spawn], None);
    cctui_server_kernel::key_authority::replace_key_scopes(&mut lock, sibling.id, &wide)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "a read-only key revoked a sibling widened to read+spawn on a stale check: {body}"
    );
    assert!(live(&db.pool, &sibling.token).await, "the widened sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_caller_revoked_mid_flight_cannot_complete_its_revoke() {
    let name = "a_caller_revoked_mid_flight_cannot_complete_its_revoke";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &USER).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[caller.id, sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(caller.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert!(!code.is_success(), "a key revoked mid-request still revoked a sibling: {code} {body}");
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_admin_revoked_mid_flight_cannot_complete_a_scope_edit() {
    let name = "an_admin_revoked_mid_flight_cannot_complete_a_scope_edit";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[admin_key.id, target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn", "dispatch"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(admin_key.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert!(!code.is_success(), "a revoked admin key widened a key mid-request: {code} {out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read"]);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_scope_edit_does_not_land_on_a_key_revoked_mid_flight() {
    let name = "a_scope_edit_does_not_land_on_a_key_revoked_mid_flight";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (mut lock, holder) = hold(&db.pool, &[admin_key.id, target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(target.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert_eq!(code, StatusCode::NOT_FOUND, "an edit landed on a key revoked under it: {out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read"]);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_delegated_key_still_revokes_a_narrower_sibling() {
    let name = "a_delegated_key_still_revokes_a_narrower_sibling";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;
    let wider = key(&db.pool, me, &USER).await;

    let uri = format!("/users/{me}/keys/{}", wider.id);
    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{body}");

    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri.clone(), None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
    assert!(!live(&db.pool, &sibling.token).await);
    assert!(live(&db.pool, &wider.token).await);

    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "a second revoke finds nothing: {body}");

    let uri = format!("/users/{me}/keys/{}", Uuid::new_v4());
    let (code, body) =
        call(db.state.clone(), caller.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn an_admin_still_edits_a_live_key_and_misses_an_unknown_one() {
    let name = "an_admin_still_edits_a_live_key_and_misses_an_unknown_one";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let (code, out) =
        call(db.state.clone(), admin_key.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read", "spawn"]);
    assert!(live(&db.pool, &target.token).await, "an edit keeps the secret working");

    let uri = format!("/users/{owner}/keys/{}/acls", Uuid::new_v4());
    let body = Some(json!({ "scopes": ["read"] }));
    let (code, out) =
        call(db.state.clone(), admin_key.token.clone(), Method::PATCH, uri, body).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{out}");
    cleanup(&db.pool, &[admin, owner]).await;
}

async fn seed_legacy_user(pool: &sqlx::PgPool, ceiling: &[Scope], token: &str) -> Uuid {
    let uid = seed_user(pool, ceiling).await;
    sqlx::query("UPDATE users SET key_hash = $1 WHERE id = $2")
        .bind(sha256_hex(token))
        .bind(uid)
        .execute(pool)
        .await
        .unwrap();
    uid
}

async fn legacy_token(pool: &sqlx::PgPool, uid: Uuid) -> (String, Uuid) {
    let token = user_token(&mint_secret());
    let id = sqlx::query_scalar(
        "INSERT INTO user_tokens (user_id, token_hash, label) VALUES ($1, $2, NULL) RETURNING id",
    )
    .bind(uid)
    .bind(sha256_hex(&token))
    .fetch_one(pool)
    .await
    .unwrap();
    (token, id)
}

#[tokio::test]
async fn an_admin_demoted_mid_flight_cannot_widen_a_key() {
    let name = "an_admin_demoted_mid_flight_cannot_widen_a_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (mut lock, holder) = hold_users(&db.pool, &[admin], &[admin_key.id, target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn", "dispatch"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    cctui_server_kernel::store::acls::set_user_ceiling(&mut lock, admin, &USER).await.unwrap();
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert_eq!(code, StatusCode::FORBIDDEN, "a demoted admin widened a key mid-request: {out}");
    assert_eq!(grant_of(&db.pool, target.id).await, ["read"]);
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_caller_narrowed_mid_flight_cannot_revoke_a_wider_sibling() {
    let name = "a_caller_narrowed_mid_flight_cannot_revoke_a_wider_sibling";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;
    let sibling = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;

    let (mut lock, holder) = hold(&db.pool, &[caller.id, sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    let narrow = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], None);
    cctui_server_kernel::key_authority::replace_key_scopes(&mut lock, caller.id, &narrow)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(
        code,
        StatusCode::FORBIDDEN,
        "a key narrowed to read revoked a read+spawn one: {body}"
    );
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_ceiling_change_queues_behind_an_in_flight_key_edit() {
    let name = "a_ceiling_change_queues_behind_an_in_flight_key_edit";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let target = key(&db.pool, owner, &[Scope::Read]).await;

    let (lock, holder) = hold(&db.pool, &[target.id]).await;
    let uri = format!("/users/{owner}/keys/{}/acls", target.id);
    let body = Some(json!({ "scopes": ["read", "spawn"] }));
    let edit = spawn_call(&db, &admin_key.token, Method::PATCH, uri, body);
    wait_behind(&db.url, holder).await;
    let uri = format!("/users/{owner}/acls");
    let ceiling =
        spawn_call(&db, &admin_key.token, Method::PATCH, uri, Some(json!({ "scopes": ["read"] })));

    let probe = sqlx::PgPool::connect(&db.url).await.expect("connect test db");
    let deadline = Instant::now() + Duration::from_secs(10);
    while waiting_behind(&probe, holder).await < 2 {
        assert!(
            !ceiling.is_finished(),
            "the owner's ceiling changed while an edit of its key was between check and commit"
        );
        assert!(Instant::now() < deadline, "the ceiling change never queued behind the edit");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    lock.commit().await.unwrap();

    let (code, out) = edit.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (code, out) = ceiling.await.unwrap();
    assert_eq!(code, StatusCode::NO_CONTENT, "{out}");
    let (code, who) =
        call(db.state.clone(), target.token.clone(), Method::GET, "/me".into(), None).await;
    assert_eq!(code, StatusCode::OK, "{who}");
    assert_eq!(who["scopes"], json!(["read"]), "the later ceiling bounds the edited key");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_legacy_token_revoked_mid_flight_cannot_complete_its_revoke() {
    let name = "a_legacy_token_revoked_mid_flight_cannot_complete_its_revoke";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let (token, token_id) = legacy_token(&db.pool, me).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE user_tokens SET revoked_at = now() WHERE id = $1")
        .bind(token_id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(code, StatusCode::UNAUTHORIZED, "a revoked legacy token revoked a key: {body}");
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_legacy_primary_rotated_mid_flight_cannot_complete_its_revoke() {
    let name = "a_legacy_primary_rotated_mid_flight_cannot_complete_its_revoke";
    let Some(db) = db(name).await else { return };
    let primary = user_token(&mint_secret());
    let me = seed_legacy_user(&db.pool, &USER, &primary).await;
    let sibling = key(&db.pool, me, &[Scope::Read]).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[sibling.id]).await;
    let uri = format!("/users/{me}/keys/{}", sibling.id);
    let revoke = spawn_call(&db, &primary, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE users SET key_hash = 'rotated-' || gen_random_uuid()::text WHERE id = $1")
        .bind(me)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = revoke.await.unwrap();
    assert_eq!(code, StatusCode::UNAUTHORIZED, "a rotated-out primary revoked a key: {body}");
    assert!(live(&db.pool, &sibling.token).await, "the sibling is still live");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn live_legacy_credentials_still_revoke_a_sibling() {
    let name = "live_legacy_credentials_still_revoke_a_sibling";
    let Some(db) = db(name).await else { return };
    let primary = user_token(&mint_secret());
    let me = seed_legacy_user(&db.pool, &USER, &primary).await;
    let (token, _) = legacy_token(&db.pool, me).await;

    for caller in [&primary, &token] {
        let sibling = key(&db.pool, me, &[Scope::Read]).await;
        let uri = format!("/users/{me}/keys/{}", sibling.id);
        let (code, body) = call(db.state.clone(), caller.clone(), Method::DELETE, uri, None).await;
        assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
        assert!(!live(&db.pool, &sibling.token).await);
    }
    cleanup(&db.pool, &[me]).await;
}

async fn standing(
    pool: &sqlx::PgPool,
    caller: &cctui_server_kernel::auth::AuthContext,
    token: &str,
    target: Uuid,
) -> Option<std::collections::BTreeSet<Scope>> {
    use cctui_server_kernel::key_authority::{Locked, ManagedKey};
    let mut tx = pool.begin().await.unwrap();
    match ManagedKey::lock(&mut tx, caller, &sha256_hex(token), caller.user_id, target)
        .await
        .unwrap()
    {
        Locked::Target { caller, .. } => Some(caller.scopes),
        Locked::CallerGone => None,
        Locked::Missing => panic!("the target is live"),
    }
}

fn context(user_id: Uuid, key_id: Uuid) -> cctui_server_kernel::auth::AuthContext {
    cctui_server_kernel::auth::AuthContext {
        user_id,
        key_id,
        machine_id: None,
        scopes: Scope::all().into_iter().collect(),
        expires_at: None,
    }
}

#[tokio::test]
async fn a_break_glass_context_is_held_to_its_keys_row() {
    let name = "a_break_glass_context_is_held_to_its_keys_row";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let env = key(&db.pool, admin, &Scope::all()).await;
    let target = key(&db.pool, admin, &[Scope::Read]).await;
    let glass = context(admin, Uuid::nil());

    let scopes = standing(&db.pool, &glass, &env.token, target.id).await;
    assert_eq!(scopes, Some(Scope::all().into_iter().collect()), "a live env key keeps admin");

    let unseeded = user_token(&mint_secret());
    assert_eq!(
        standing(&db.pool, &glass, &unseeded, target.id).await,
        None,
        "no row, no authority"
    );

    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(env.id)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(standing(&db.pool, &glass, &env.token, target.id).await, None, "a revoked env key");
    cleanup(&db.pool, &[admin]).await;
}

#[tokio::test]
async fn a_legacy_machine_key_stands_until_revoked() {
    let name = "a_legacy_machine_key_stands_until_revoked";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &[Scope::Read, Scope::Admin]).await;
    let target = key(&db.pool, me, &[Scope::Read]).await;
    let token = user_token(&mint_secret());
    let mid = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
         VALUES ($1, $2, $3, $4, 'persistent', 'prev')",
    )
    .bind(mid)
    .bind(me)
    .bind(format!("host-{mid}"))
    .bind(sha256_hex(&token))
    .execute(&db.pool)
    .await
    .unwrap();
    let machine = context(me, mid);

    let scopes = standing(&db.pool, &machine, &token, target.id).await;
    assert_eq!(scopes, Some([Scope::Read, Scope::Admin].into_iter().collect()), "ctx ∩ ceiling");

    sqlx::query("UPDATE machines SET revoked_at = now() WHERE id = $1")
        .bind(mid)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(standing(&db.pool, &machine, &token, target.id).await, None);
    cleanup(&db.pool, &[me]).await;
}

async fn keys_of(pool: &sqlx::PgPool, uid: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM auth_keys WHERE user_id = $1")
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_admin_demoted_mid_mint_cannot_mint_for_another_user() {
    let name = "an_admin_demoted_mid_mint_cannot_mint_for_another_user";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;

    for (uri, body) in [
        (format!("/users/{owner}/keys"), json!({ "label": "x", "scopes": ["read", "spawn"] })),
        (format!("/users/{owner}/tokens"), json!({ "label": "x" })),
    ] {
        cctui_server_kernel::store::acls::set_user_ceiling(
            &mut db.pool.acquire().await.unwrap(),
            admin,
            &Scope::all(),
        )
        .await
        .unwrap();
        let before = keys_of(&db.pool, owner).await;
        let (mut lock, holder) = hold_users(&db.pool, &[admin, owner], &[admin_key.id]).await;
        let mint = spawn_call(&db, &admin_key.token, Method::POST, uri.clone(), Some(body));
        wait_behind(&db.url, holder).await;
        cctui_server_kernel::store::acls::set_user_ceiling(&mut lock, admin, &USER).await.unwrap();
        lock.commit().await.unwrap();

        let (code, out) = mint.await.unwrap();
        assert_eq!(
            code,
            StatusCode::FORBIDDEN,
            "{uri}: a demoted admin minted for another user: {out}"
        );
        assert_eq!(keys_of(&db.pool, owner).await, before, "{uri}: nothing was minted");
    }
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_caller_revoked_mid_mint_cannot_mint() {
    let name = "a_caller_revoked_mid_mint_cannot_mint";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;

    for (uri, body) in [
        (format!("/users/{me}/keys"), json!({ "label": "x", "scopes": ["read"] })),
        (format!("/users/{me}/tokens"), json!({ "label": "x" })),
    ] {
        let caller = key(&db.pool, me, &USER).await;
        let before = keys_of(&db.pool, me).await;
        let (mut lock, holder) = hold_users(&db.pool, &[me], &[caller.id]).await;
        let mint = spawn_call(&db, &caller.token, Method::POST, uri.clone(), Some(body));
        wait_behind(&db.url, holder).await;
        sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
            .bind(caller.id)
            .execute(&mut *lock)
            .await
            .unwrap();
        lock.commit().await.unwrap();

        let (code, out) = mint.await.unwrap();
        assert_eq!(
            code,
            StatusCode::UNAUTHORIZED,
            "{uri}: a key revoked mid-request minted: {out}"
        );
        assert_eq!(keys_of(&db.pool, me).await, before, "{uri}: nothing was minted");
    }
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_legacy_token_revoked_mid_mint_cannot_mint() {
    let name = "a_legacy_token_revoked_mid_mint_cannot_mint";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let (token, token_id) = legacy_token(&db.pool, me).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[]).await;
    let uri = format!("/users/{me}/keys");
    let body = Some(json!({ "label": "x", "scopes": ["read"] }));
    let mint = spawn_call(&db, &token, Method::POST, uri, body);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE user_tokens SET revoked_at = now() WHERE id = $1")
        .bind(token_id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = mint.await.unwrap();
    assert_eq!(code, StatusCode::UNAUTHORIZED, "a revoked legacy token minted: {out}");
    assert_eq!(keys_of(&db.pool, me).await, 0, "nothing was minted");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_mint_is_capped_by_a_ceiling_lowered_mid_flight() {
    let name = "a_mint_is_capped_by_a_ceiling_lowered_mid_flight";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &USER).await;
    let caller = key(&db.pool, me, &USER).await;

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[caller.id]).await;
    let uri = format!("/users/{me}/keys");
    let body = Some(json!({ "label": "x", "scopes": ["read", "spawn", "dispatch"] }));
    let mint = spawn_call(&db, &caller.token, Method::POST, uri, body);
    wait_behind(&db.url, holder).await;
    cctui_server_kernel::store::acls::set_user_ceiling(&mut lock, me, &[Scope::Read])
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, out) = mint.await.unwrap();
    assert_eq!(code, StatusCode::OK, "{out}");
    let kid: Uuid = serde_json::from_value(out["id"].clone()).unwrap();
    assert_eq!(
        grant_of(&db.pool, kid).await,
        ["read"],
        "granted past the ceiling it committed under"
    );
    assert_eq!(out["scopes"], json!(["read"]), "the response reports what was granted");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn live_callers_still_mint_on_both_routes() {
    let name = "live_callers_still_mint_on_both_routes";
    let Some(db) = db(name).await else { return };
    let primary = user_token(&mint_secret());
    let me = seed_legacy_user(&db.pool, &USER, &primary).await;
    let (token, _) = legacy_token(&db.pool, me).await;
    let modern = key(&db.pool, me, &[Scope::Read, Scope::Spawn]).await;

    for caller in [&primary, &token, &modern.token] {
        let uri = format!("/users/{me}/keys");
        let body = Some(json!({ "label": "x", "scopes": ["read", "spawn", "dispatch"] }));
        let (code, out) = call(db.state.clone(), caller.clone(), Method::POST, uri, body).await;
        assert_eq!(code, StatusCode::OK, "{out}");
        let uri = format!("/users/{me}/tokens");
        let body = Some(json!({ "label": "x" }));
        let (code, out) = call(db.state.clone(), caller.clone(), Method::POST, uri, body).await;
        assert_eq!(code, StatusCode::OK, "{out}");
    }
    let uri = format!("/users/{me}/keys");
    let body = Some(json!({ "label": "x", "scopes": ["read", "spawn", "dispatch"] }));
    let (_, out) = call(db.state.clone(), modern.token.clone(), Method::POST, uri, body).await;
    assert_eq!(out["scopes"], json!(["read", "spawn"]), "still capped by the issuer");
    cleanup(&db.pool, &[me]).await;
}

const ENROLLER: [Scope; 4] = [Scope::Read, Scope::Spawn, Scope::Dispatch, Scope::Enroll];

async fn authenticates(pool: &sqlx::PgPool, token: &str) -> bool {
    cctui_server_kernel::auth::AuthConfig::new(vec![], pool.clone()).validate(token).await.is_some()
}

struct Credential {
    id: Uuid,
    token: String,
}

async fn dispatcher(pool: &sqlx::PgPool, uid: Uuid, scopes: &[Scope]) -> Credential {
    let id = Uuid::new_v4();
    let token = cctui_server_kernel::auth::machine_token(&mint_secret());
    let hash = sha256_hex(&token);
    sqlx::query(
        "INSERT INTO dispatchers (id, user_id, name, kind, key_hash, key_preview) \
         VALUES ($1, $2, $3, 'http', $4, 'prev')",
    )
    .bind(id)
    .bind(uid)
    .bind(format!("d-{id}"))
    .bind(&hash)
    .execute(pool)
    .await
    .unwrap();
    let new = NewKey {
        user_id: uid,
        key_hash: &hash,
        key_preview: Some("prev"),
        label: Some("d"),
        kind: "dispatcher",
        machine_id: None,
        dispatcher_id: Some(id),
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture(scopes.iter().copied(), None);
    register_key(pool, new, grant).await.unwrap();
    Credential { id, token }
}

async fn deleted(pool: &sqlx::PgPool, dispatcher: Uuid) -> bool {
    sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM dispatchers WHERE id = $1")
        .bind(dispatcher)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_short_lived_enroll_key_cannot_retire_a_permanent_dispatcher() {
    let name = "a_short_lived_enroll_key_cannot_retire_a_permanent_dispatcher";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let brief = key(&db.pool, me, &[Scope::Read, Scope::Enroll]).await;
    sqlx::query("UPDATE auth_keys SET expires_at = now() + interval '1 day' WHERE id = $1")
        .bind(brief.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let target = dispatcher(&db.pool, me, &USER).await;

    let uri = format!("/dispatchers/{}", target.id);
    let (code, body) = call(db.state.clone(), brief.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "a 1-day read+enroll key retired a dispatcher: {body}");
    assert!(!deleted(&db.pool, target.id).await);
    assert!(authenticates(&db.pool, &target.token).await, "the dispatcher key still works");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn the_owners_full_key_retires_its_dispatcher() {
    let name = "the_owners_full_key_retires_its_dispatcher";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let full = key(&db.pool, me, &ENROLLER).await;
    let target = dispatcher(&db.pool, me, &USER).await;

    let uri = format!("/dispatchers/{}", target.id);
    let (code, body) =
        call(db.state.clone(), full.token.clone(), Method::DELETE, uri.clone(), None).await;
    assert_eq!(code, StatusCode::NO_CONTENT, "{body}");
    assert!(deleted(&db.pool, target.id).await);
    assert!(!authenticates(&db.pool, &target.token).await, "its key is revoked");
    let (code, body) = call(db.state.clone(), full.token.clone(), Method::DELETE, uri, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{body}");
    cleanup(&db.pool, &[me]).await;
}

#[tokio::test]
async fn a_caller_revoked_mid_delete_cannot_retire_a_dispatcher() {
    let name = "a_caller_revoked_mid_delete_cannot_retire_a_dispatcher";
    let Some(db) = db(name).await else { return };
    let me = seed_user(&db.pool, &ENROLLER).await;
    let caller = key(&db.pool, me, &ENROLLER).await;
    let target = dispatcher(&db.pool, me, &USER).await;
    let target_key: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE dispatcher_id = $1")
        .bind(target.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let (mut lock, holder) = hold_users(&db.pool, &[me], &[caller.id, target_key]).await;
    let uri = format!("/dispatchers/{}", target.id);
    let delete = spawn_call(&db, &caller.token, Method::DELETE, uri, None);
    wait_behind(&db.url, holder).await;
    sqlx::query("UPDATE auth_keys SET revoked_at = now() WHERE id = $1")
        .bind(caller.id)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();

    let (code, body) = delete.await.unwrap();
    assert_eq!(
        code,
        StatusCode::UNAUTHORIZED,
        "a key revoked mid-request retired a dispatcher: {body}"
    );
    assert!(!deleted(&db.pool, target.id).await);
    assert!(authenticates(&db.pool, &target.token).await);
    cleanup(&db.pool, &[me]).await;
}

async fn legacy_machine(pool: &sqlx::PgPool, uid: Uuid) -> Credential {
    let id = Uuid::new_v4();
    let token = cctui_server_kernel::auth::machine_token(&mint_secret());
    sqlx::query(
        "INSERT INTO machines (id, user_id, name, key_hash, kind, key_preview) \
         VALUES ($1, $2, $3, $4, 'persistent', 'prev')",
    )
    .bind(id)
    .bind(uid)
    .bind(format!("host-{id}"))
    .bind(sha256_hex(&token))
    .execute(pool)
    .await
    .unwrap();
    Credential { id, token }
}

async fn machine(
    pool: &sqlx::PgPool,
    uid: Uuid,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Credential {
    let host = legacy_machine(pool, uid).await;
    let hash = sha256_hex(&host.token);
    let new = NewKey {
        user_id: uid,
        key_hash: &hash,
        key_preview: Some("prev"),
        label: Some("host"),
        kind: "machine",
        machine_id: Some(host.id),
        dispatcher_id: None,
        session_id: None,
        passkey_id: None,
    };
    let grant = cctui_server_kernel::key_authority::Grant::fixture([Scope::Read], None);
    let key_id = register_key(pool, new, grant).await.unwrap();
    sqlx::query("UPDATE auth_keys SET expires_at = $1 WHERE id = $2")
        .bind(expires_at)
        .bind(key_id)
        .execute(pool)
        .await
        .unwrap();
    host
}

async fn rotate(db: &Db, admin: &str, machine: Uuid) -> (StatusCode, Value) {
    let uri = format!("/admin/machines/{machine}/rotate");
    call(db.state.clone(), admin.to_owned(), Method::POST, uri, None).await
}

async fn key_expiry(pool: &sqlx::PgPool, token: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    sqlx::query_scalar("SELECT expires_at FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(token))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn rotating_a_live_machine_key_keeps_its_expiry() {
    let name = "rotating_a_live_machine_key_keeps_its_expiry";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let at = chrono::Utc::now() + chrono::Duration::days(10);
    let host = machine(&db.pool, owner, Some(at)).await;
    let before = key_expiry(&db.pool, &host.token).await;

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await, "the new key works");
    assert!(!authenticates(&db.pool, &host.token).await, "the old key is retired");
    assert_eq!(key_expiry(&db.pool, fresh).await, before, "rotation keeps the lifetime");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn rotating_an_expired_machine_key_as_a_full_admin_yields_a_working_key() {
    let name = "rotating_an_expired_machine_key_as_a_full_admin_yields_a_working_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let past = chrono::Utc::now() - chrono::Duration::days(1);
    let host = machine(&db.pool, owner, Some(past)).await;

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await, "rotation handed back a dead key: {out}");
    assert_eq!(key_expiry(&db.pool, fresh).await, None, "renewed by a permanent full admin");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_narrowed_admin_cannot_renew_an_expired_or_legacy_machine_key() {
    let name = "a_narrowed_admin_cannot_renew_an_expired_or_legacy_machine_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let narrow = key(&db.pool, admin, &[Scope::Admin, Scope::Read]).await;
    let owner = seed_user(&db.pool, &USER).await;
    let past = chrono::Utc::now() - chrono::Duration::days(1);

    for host in [machine(&db.pool, owner, Some(past)).await, legacy_machine(&db.pool, owner).await]
    {
        let hash: String = sqlx::query_scalar("SELECT key_hash FROM machines WHERE id = $1")
            .bind(host.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let (code, out) = rotate(&db, &narrow.token, host.id).await;
        assert_eq!(code, StatusCode::CONFLICT, "a narrowed admin renewed a machine key: {out}");
        let after: String = sqlx::query_scalar("SELECT key_hash FROM machines WHERE id = $1")
            .bind(host.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(after, hash, "the machine is untouched");
    }
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_full_admin_renews_a_legacy_machine_key() {
    let name = "a_full_admin_renews_a_legacy_machine_key";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &[Scope::Read, Scope::Spawn, Scope::Admin]).await;
    let host = legacy_machine(&db.pool, owner).await;
    assert!(authenticates(&db.pool, &host.token).await, "the legacy key works");

    let (code, out) = rotate(&db, &admin_key.token, host.id).await;
    assert_eq!(code, StatusCode::OK, "{out}");
    let fresh = out["key"].as_str().unwrap();
    assert!(authenticates(&db.pool, fresh).await);
    assert!(!authenticates(&db.pool, &host.token).await, "the legacy secret is retired");
    assert_eq!(key_expiry(&db.pool, fresh).await, None);
    let kid: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE key_hash = $1")
        .bind(sha256_hex(fresh))
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(grant_of(&db.pool, kid).await, ["read", "spawn"], "a machine never holds admin");
    cleanup(&db.pool, &[admin, owner]).await;
}

#[tokio::test]
async fn a_machine_rotation_is_never_half_applied() {
    let name = "a_machine_rotation_is_never_half_applied";
    let Some(db) = db(name).await else { return };
    let admin = seed_user(&db.pool, &Scope::all()).await;
    let admin_key = key(&db.pool, admin, &Scope::all()).await;
    let owner = seed_user(&db.pool, &USER).await;
    let host = machine(&db.pool, owner, None).await;
    let host_key: Uuid = sqlx::query_scalar("SELECT id FROM auth_keys WHERE machine_id = $1")
        .bind(host.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let (lock, holder) = hold(&db.pool, &[host_key]).await;
    let uri = format!("/admin/machines/{}/rotate", host.id);
    let rotation = spawn_call(&db, &admin_key.token, Method::POST, uri, None);
    wait_behind(&db.url, holder).await;
    let (machine_hash, key_hash): (String, String) = sqlx::query_as(
        "SELECT m.key_hash, k.key_hash FROM machines m JOIN auth_keys k ON k.id = $2 WHERE m.id = $1",
    )
    .bind(host.id)
    .bind(host_key)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(machine_hash, key_hash, "the machine row moved before its key did");
    lock.commit().await.unwrap();

    let (code, out) = rotation.await.unwrap();
    assert_eq!(code, StatusCode::OK, "{out}");
    assert!(authenticates(&db.pool, out["key"].as_str().unwrap()).await);
    cleanup(&db.pool, &[admin, owner]).await;
}
